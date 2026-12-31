// The timeline dock's transport, jumps and days ("Anatomy" and "Bigger jumps without clutter"), as
// plain functions so every rule is tested without a browser: the speeds and their labels, what a jump does from where
// the playhead stands (or from live), the day control under the time, the calendar of the last 30 days, which keys
// move the playhead, and the press that tells a tap on a 30 s button from a hold. The jumps themselves (offsets,
// same time of day, the clamp to the oldest footage) are the timeline package's (`timeline/jumps.ts`).
import type { Clock } from './grid-pictures';
import { HOLD_JUMP_STEPS, jumpByDay, jumpByOffset, JUMP_10S_US, JUMP_1H_US, JUMP_1M_US, JUMP_30S_US, type HoldJumpStep } from './timeline/jumps';
import {
  addCalendarDays, diffCalendarDays, formatDayLabel, localDateKey, localDateOf, localMidnightUs, zonedParts,
  type LocalDate, type LocalDayKey,
} from './timeline/timezone';

// Speeds -------------------------------------------------------------------------------------------------------------

/** The speeds, in quarters of normal speed as the media session takes them: 0.25×, 0.5×, 1×, 2×, 4×, 8×, 16×. */
export const SPEEDS = [1, 2, 4, 8, 16, 32, 64] as const;
export type Speed = (typeof SPEEDS)[number];
/** 1×. */
export const NORMAL_SPEED: Speed = 4;
/** Above this (4×) the server sends key pictures only (api.md, Recorded playback), and the menu says so. */
export const KEY_PICTURES_ABOVE: Speed = 16;

/** "0.25×", "0.5×", "1×" … "16×". */
export function speedLabel(speed: number): string {
  return `${speed / 4}×`;
}

/** The server sends only key pictures at this speed. */
export function keyPicturesOnly(speed: number): boolean {
  return speed > KEY_PICTURES_ABOVE;
}

/** J (−1), K (0, back to 1×) and L (+1): the next speed down or up, held at the ends. */
export function stepSpeed(speed: number, direction: -1 | 0 | 1): Speed {
  if (direction === 0) return NORMAL_SPEED;
  const index = SPEEDS.indexOf(speed as Speed);
  const from = index < 0 ? SPEEDS.indexOf(NORMAL_SPEED) : index;
  return SPEEDS[Math.min(SPEEDS.length - 1, Math.max(0, from + direction))];
}

// Jumps --------------------------------------------------------------------------------------------------------------

/** A jump: by a time (signed), or by whole days at the same time of day. */
export type Jump = { readonly kind: 'offset'; readonly deltaUs: number } | { readonly kind: 'days'; readonly days: number };

/** Where the dock stands for a jump: live or not, the playhead, now, the oldest footage (null when not known). */
export type JumpFrom = {
  readonly live: boolean;
  readonly playheadUs: number;
  readonly nowUs: number;
  readonly earliestUs: number | null;
  readonly timeZone: string;
};

/**
 * What a jump does: nothing (forward while live: there is nothing later), live (a jump forward to now or past it), or
 * a recorded time (`clamped` when it would have been before the oldest footage and stops at it instead).
 */
export type JumpOutcome =
  | { readonly kind: 'none' }
  | { readonly kind: 'live' }
  | { readonly kind: 'recorded'; readonly timeUs: number; readonly clamped: boolean };

/** A jump from live counts from now; otherwise from the playhead. */
export function jumpOutcome(from: JumpFrom, jump: Jump): JumpOutcome {
  const forward = jump.kind === 'offset' ? jump.deltaUs > 0 : jump.days > 0;
  if (from.live && forward) return { kind: 'none' };
  const base = from.live ? from.nowUs : from.playheadUs;
  const bounds = { earliestUs: from.earliestUs, nowUs: from.nowUs };
  const result = jump.kind === 'offset'
    ? jumpByOffset(base, jump.deltaUs, bounds)
    : jumpByDay(base, jump.days, from.timeZone, bounds);
  if (result.goLive) return { kind: 'live' };
  return { kind: 'recorded', timeUs: result.timeUs, clamped: result.clampedToEarliest };
}

/** The 30 s buttons' tap. */
export const BACK_30S: Jump = { kind: 'offset', deltaUs: -JUMP_30S_US };
export const FORWARD_30S: Jump = { kind: 'offset', deltaUs: JUMP_30S_US };

/** One entry of a 30 s button's hold menu: its words and its jump. */
export type HoldEntry = { readonly label: string; readonly jump: Jump };

/** The hold menu of ↺30s (direction −1) or 30s↻ (+1), in the apps' words: 5 minutes, 30 minutes, 2 hours, 1 day. */
export function holdMenu(direction: -1 | 1, steps: readonly HoldJumpStep[] = HOLD_JUMP_STEPS): HoldEntry[] {
  return steps.map((step) => ({
    label: step.label,
    jump: step.kind === 'day' ? { kind: 'days', days: direction * step.days } : { kind: 'offset', deltaUs: direction * step.durationUs },
  }));
}

/** The last entry of the same menu, what [ and ] do. */
export const holdStepLabel = (direction: -1 | 1): string => `${direction < 0 ? 'Previous' : 'Next'} event or break`;

/** How long a 30 s button is held before its menu opens (a ring fills over this time). */
export const HOLD_MS = 420;

/**
 * Tells a tap on a 30 s button from a hold: `down` starts the hold, and after HOLD_MS it opens the menu (`held`);
 * `up` before then is a tap (`tapped`); `cancel` (the pointer cancelled or left, or the button went) is neither. A
 * right-click opens the menu at once and is not a press here.
 */
export class HoldPress {
  private cancelTimer?: () => void;
  private pressing = false;

  constructor(private readonly clock: Clock, private readonly tapped: () => void, private readonly held: () => void, private readonly holdMs = HOLD_MS) {}

  /** The hold is under way (the ring is filling). */
  get holding(): boolean { return this.cancelTimer !== undefined; }

  down() {
    this.cancel();
    this.pressing = true;
    this.cancelTimer = this.clock.after(this.holdMs, () => {
      this.cancelTimer = undefined;
      this.pressing = false;
      this.held();
    });
  }

  up() {
    if (!this.pressing) return;
    this.pressing = false;
    if (!this.cancelTimer) return;
    this.cancelTimer();
    this.cancelTimer = undefined;
    this.tapped();
  }

  cancel() {
    this.pressing = false;
    this.cancelTimer?.();
    this.cancelTimer = undefined;
  }
}

// Keys ---------------------------------------------------------------------------------------------------------------

/**
 * What a key does to the transport ("Keyboard and the cheat sheet"; the key table's Timeline and
 * playback section, `keys.ts`): ← → 10 s, Shift+← → 1 min, PgUp PgDn 1 h, Shift+PgUp PgDn the previous or next day at
 * the same time, R back 30 s, [ ] the previous or next event (or break in recording), G live, J K L the speed, S a
 * snapshot, E save; with the timeline up (`panelUp`), − and = (or +) zoom the timeline out and in and 0 takes it back
 * to 1 h (with it down, 0 is the tenth camera's). Null for any other key.
 */
export type TransportKey =
  | { readonly kind: 'jump'; readonly jump: Jump }
  | { readonly kind: 'event'; readonly direction: -1 | 1 }
  | { readonly kind: 'live' }
  | { readonly kind: 'speed'; readonly direction: -1 | 0 | 1 }
  | { readonly kind: 'zoom'; readonly direction: -1 | 0 | 1 }
  | { readonly kind: 'snapshot' }
  | { readonly kind: 'save' };

export function transportKey(key: string, shift: boolean, panelUp = true): TransportKey | null {
  const offset = (deltaUs: number): TransportKey => ({ kind: 'jump', jump: { kind: 'offset', deltaUs } });
  switch (key) {
    case 'ArrowLeft': return offset(shift ? -JUMP_1M_US : -JUMP_10S_US);
    case 'ArrowRight': return offset(shift ? JUMP_1M_US : JUMP_10S_US);
    case 'PageUp': return shift ? { kind: 'jump', jump: { kind: 'days', days: -1 } } : offset(-JUMP_1H_US);
    case 'PageDown': return shift ? { kind: 'jump', jump: { kind: 'days', days: 1 } } : offset(JUMP_1H_US);
    // = and + zoom in with or without Shift: on many keyboards one of them needs it.
    case '=': case '+': return panelUp ? { kind: 'zoom', direction: 1 } : null;
    default: break;
  }
  if (shift) return null;
  switch (key) {
    case 'r': case 'R': return offset(-JUMP_30S_US);
    case '[': return { kind: 'event', direction: -1 };
    case ']': return { kind: 'event', direction: 1 };
    case 'g': case 'G': return { kind: 'live' };
    case 'j': case 'J': return { kind: 'speed', direction: -1 };
    case 'k': case 'K': return { kind: 'speed', direction: 0 };
    case 'l': case 'L': return { kind: 'speed', direction: 1 };
    case '-': return panelUp ? { kind: 'zoom', direction: -1 } : null;
    case '0': return panelUp ? { kind: 'zoom', direction: 0 } : null;
    case 's': case 'S': return { kind: 'snapshot' };
    case 'e': case 'E': return { kind: 'save' };
    default: return null;
  }
}

/** A key event as `transportKeyAllowed` reads it. */
export type TransportKeyEvent = {
  readonly key: string;
  readonly shiftKey: boolean;
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly altKey: boolean;
  readonly isComposing?: boolean;
  readonly defaultPrevented?: boolean;
  readonly repeat: boolean;
};

const SHIFTED = new Set(['ArrowLeft', 'ArrowRight', 'PageUp', 'PageDown', '=', '+']);

/**
 * The grid's key rule (no modifier, never while typing, never a held key's repeats), except that Shift is allowed with
 * ← → PgUp PgDn, which it changes, and with = and +, which some keyboards need it for. Not with focus on a range slider (its own arrows and page keys move it), in a
 * menu (its own arrows walk it) or in a dialog.
 */
export function transportKeyAllowed(event: TransportKeyEvent, target: { closest?: (selector: string) => unknown } | null): boolean {
  if (event.ctrlKey || event.metaKey || event.altKey || event.isComposing || event.defaultPrevented || event.repeat) return false;
  if (event.shiftKey && !SHIFTED.has(event.key)) return false;
  const busy = target?.closest?.('input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="menu"], [role="dialog"], dialog');
  return !busy;
}

// Days ---------------------------------------------------------------------------------------------------------------

/** The day control under the time: the day of the picture, and whether ‹ and › lead anywhere. */
export type DayControl = {
  readonly label: string;
  /** An earlier day holds footage (or the oldest footage is not known yet). */
  readonly previous: boolean;
  /** Not live: › goes to the next day at the same time, or live when that is later than now. */
  readonly next: boolean;
};

export type DayFrom = JumpFrom;

/** The day the dock's picture is from: now while live, else the playhead's. */
function baseUs(from: DayFrom): number {
  return from.live ? from.nowUs : from.playheadUs;
}

export function dayControl(from: DayFrom): DayControl {
  const base = baseUs(from);
  const midnight = localMidnightUs(localDateOf(base, from.timeZone), from.timeZone);
  return {
    label: formatDayLabel(base, from.nowUs, from.timeZone),
    previous: from.earliestUs === null || from.earliestUs < midnight,
    next: !from.live,
  };
}

/** How many days the calendar offers: today and the 29 before it. */
export const CALENDAR_DAYS = 30;

export type CalendarDay = {
  readonly key: LocalDayKey;
  /** The day of the month, as drawn. */
  readonly day: number;
  /** "Fri 11 Dec", for assistive technology and the title. */
  readonly label: string;
  /** available: has footage or may have; before-oldest: ends before the oldest footage (greyed); future: after today. */
  readonly state: 'available' | 'before-oldest' | 'future';
  /** The day of the picture on screen. */
  readonly current: boolean;
  readonly today: boolean;
};

export type Calendar = {
  /** "16 Nov – 15 Dec". */
  readonly range: string;
  /** Weeks from Monday to Sunday; null for a day before the 30 the calendar offers. */
  readonly weeks: readonly (readonly (CalendarDay | null)[])[];
};

const WEEK_DAYS = 7;

function dayLabel(date: LocalDate, timeZone: string): string {
  const p = zonedParts(localMidnightUs(date, timeZone) + 12 * 3_600_000_000, timeZone);
  return `${p.weekday} ${p.day} ${p.monthShort}`;
}

/** Monday 0 … Sunday 6, for a local date (the weekday of a date does not depend on the zone). */
function mondayIndex(date: LocalDate): number {
  return (new Date(Date.UTC(date.year, date.month - 1, date.day)).getUTCDay() + 6) % 7;
}

/**
 * The calendar of the last 30 days, in weeks from Monday, ending with the week of today (its later days are future and
 * cannot be picked). A day that ends at or before the oldest footage is greyed; with the oldest footage not known,
 * none is.
 */
export function calendar(from: DayFrom): Calendar {
  const { nowUs, earliestUs, timeZone } = from;
  const today = localDateOf(nowUs, timeZone);
  const currentKey = localDateKey(localDateOf(baseUs(from), timeZone));
  const first = addCalendarDays(today, -(CALENDAR_DAYS - 1));
  const lead = mondayIndex(first);
  const trail = WEEK_DAYS - 1 - mondayIndex(today);
  const cells: (CalendarDay | null)[] = Array.from({ length: lead }, () => null);
  for (let offset = 0; offset < CALENDAR_DAYS + trail; offset++) {
    const date = addCalendarDays(first, offset);
    const key = localDateKey(date);
    const ends = localMidnightUs(addCalendarDays(date, 1), timeZone);
    const future = offset >= CALENDAR_DAYS;
    cells.push({
      key, day: date.day, label: dayLabel(date, timeZone),
      state: future ? 'future' : earliestUs !== null && ends <= earliestUs ? 'before-oldest' : 'available',
      current: key === currentKey, today: offset === CALENDAR_DAYS - 1,
    });
  }
  const weeks: (CalendarDay | null)[][] = [];
  for (let i = 0; i < cells.length; i += WEEK_DAYS) weeks.push(cells.slice(i, i + WEEK_DAYS));
  const short = (date: LocalDate) => dayLabel(date, timeZone).split(' ').slice(1).join(' ');
  return { range: `${short(first)} – ${short(today)}`, weeks };
}

/**
 * The calendar's Today button: today's own cell, and whether picking it does anything. On today already it doesn't,
 * unless the hours in view have been moved `away` from the picture and come back to it (the all-cameras timeline).
 */
export function todayButton(month: Calendar, away = false): { readonly day: CalendarDay; readonly enabled: boolean } | null {
  const day = month.weeks.flat().find((each) => each?.today);
  return day ? { day, enabled: day.state === 'available' && (!day.current || away) } : null;
}

/** Picking a day in the calendar: that day at the time of day the picture is at (from live, now's). */
export function calendarJump(from: DayFrom, key: LocalDayKey): Jump {
  const [year, month, day] = key.split('-').map(Number);
  return { kind: 'days', days: diffCalendarDays({ year, month, day }, localDateOf(baseUs(from), from.timeZone)) };
}

/**
 * What picking a day does: that day at the same time of day, clamped to the oldest footage, or live when that time is
 * later than now. The day already shown keeps the playhead where it is; today from live stays live.
 */
export function calendarOutcome(from: DayFrom, key: LocalDayKey): JumpOutcome {
  const jump = calendarJump(from, key);
  // The day already shown: nothing, live or not (a seek to the same time would interrupt play).
  if (jump.kind === 'days' && jump.days === 0) return { kind: 'none' };
  return jumpOutcome(from, jump);
}

/** A stream's oldest footage in the footage mirror's entry (api.md, Footage). */
type MirrorStream = { readonly earliest_us: number } | null | undefined;

/**
 * The oldest footage the screen knows: `anyUs`, on either stream, for jumps and the day control (the coverage loaded
 * for the dock, else the footage mirror's entry, so a jump with the panel still down is held there too), and
 * `mainUs`, the main stream's, for clips, which are always of the main stream (an older sub stream must not move a
 * clip onto time the main stream no longer has). Without a footage mirror, coverage's own oldest per stream gives it.
 * `mainAbsent`: the mirror's entry has no main stream footage at all (sub footage alone does not count).
 */
export function knownOldest(
  coverage: { readonly earliestUs: number | null; readonly mainEarliestUs: number | null },
  footage: { readonly main?: MirrorStream; readonly sub?: MirrorStream } | null,
): { anyUs: number | null; mainUs: number | null; mainAbsent: boolean } {
  const mirrored = [footage?.main?.earliest_us, footage?.sub?.earliest_us].filter((v): v is number => typeof v === 'number');
  const anyUs = coverage.earliestUs ?? (mirrored.length ? Math.min(...mirrored) : null);
  const mainUs = footage ? (footage.main?.earliest_us ?? null) : coverage.mainEarliestUs;
  // The mirror's entry says the main stream has no footage (it may have sub footage): nothing of the main stream to save.
  const mainAbsent = footage !== null && footage.main === null;
  return { anyUs, mainUs, mainAbsent };
}
