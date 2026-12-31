import { describe, expect, it } from 'vitest';
import {
  BACK_30S, calendar, calendarOutcome, dayControl, FORWARD_30S, HOLD_MS, holdMenu, HoldPress, jumpOutcome, keyPicturesOnly, knownOldest,
  NORMAL_SPEED, SPEEDS, speedLabel, stepSpeed, transportKey, transportKeyAllowed, type JumpFrom, type TransportKeyEvent,
} from '../src/ui/camera-transport';
import { formatTime, localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { FakeClock } from './camera-fakes';

const tz = 'Europe/London';
/** A local time in London as UTC microseconds. */
const at = (year: number, month: number, day: number, hour: number, minute = 0, second = 0) =>
  localDateTimeToUtcUs({ year, month, day }, hour, minute, second, tz);

// Now is Tue 15 Dec 2026, 14:00:00 in London; the oldest footage is Sat 12 Dec 2026 at 09:30.
const NOW = at(2026, 12, 15, 14);
const OLDEST = at(2026, 12, 12, 9, 30);
const from = (over: Partial<JumpFrom> = {}): JumpFrom => ({ live: false, playheadUs: at(2026, 12, 14, 11, 43, 15), nowUs: NOW, earliestUs: OLDEST, timeZone: tz, ...over });

describe('speeds', () => {
  it('offers 0.25× to 16×, labelled, with key pictures only above 4×', () => {
    expect(SPEEDS.map(speedLabel)).toEqual(['0.25×', '0.5×', '1×', '2×', '4×', '8×', '16×']);
    expect(SPEEDS.filter(keyPicturesOnly).map(speedLabel)).toEqual(['8×', '16×']);
    expect(speedLabel(NORMAL_SPEED)).toBe('1×');
  });

  it.each([
    { speed: 4, direction: -1, expected: 2 }, { speed: 4, direction: 1, expected: 8 }, { speed: 1, direction: -1, expected: 1 },
    { speed: 64, direction: 1, expected: 64 }, { speed: 64, direction: 0, expected: 4 }, { speed: 3, direction: 1, expected: 8 },
  ] as const)('J K L from $speed step $direction gives $expected', ({ speed, direction, expected }) => {
    expect(stepSpeed(speed, direction)).toBe(expected);
  });
});

describe('jumps from the dock', () => {
  it.each([
    { name: '↺30s', jump: BACK_30S, deltaUs: -30 * SEC_US },
    { name: '30s↻', jump: FORWARD_30S, deltaUs: 30 * SEC_US },
  ])('$name moves the playhead by 30 s', ({ jump, deltaUs }) => {
    const f = from();
    expect(jumpOutcome(f, jump)).toEqual({ kind: 'recorded', timeUs: f.playheadUs + deltaUs, clamped: false });
  });

  it('back from live counts from now; forward from live does nothing', () => {
    expect(jumpOutcome(from({ live: true }), BACK_30S)).toEqual({ kind: 'recorded', timeUs: NOW - 30 * SEC_US, clamped: false });
    expect(jumpOutcome(from({ live: true }), FORWARD_30S)).toEqual({ kind: 'none' });
    expect(jumpOutcome(from({ live: true }), { kind: 'days', days: 1 })).toEqual({ kind: 'none' });
  });

  it('forward to now or past it goes live', () => {
    expect(jumpOutcome(from({ playheadUs: NOW - 20 * SEC_US }), FORWARD_30S)).toEqual({ kind: 'live' });
    expect(jumpOutcome(from({ playheadUs: NOW - 30 * SEC_US }), FORWARD_30S)).toEqual({ kind: 'live' });
    expect(jumpOutcome(from({ playheadUs: NOW - 31 * SEC_US }), FORWARD_30S)).toEqual({ kind: 'recorded', timeUs: NOW - SEC_US, clamped: false });
  });

  it('back past the oldest footage stops at it', () => {
    expect(jumpOutcome(from({ playheadUs: OLDEST + 10 * SEC_US }), BACK_30S)).toEqual({ kind: 'recorded', timeUs: OLDEST, clamped: true });
  });

  it('with the oldest footage not known, nothing clamps', () => {
    const f = from({ earliestUs: null, playheadUs: OLDEST });
    expect(jumpOutcome(f, BACK_30S)).toEqual({ kind: 'recorded', timeUs: OLDEST - 30 * SEC_US, clamped: false });
  });
});

describe('the hold menu', () => {
  it('says the same lengths back and forward, in the apps’ words', () => {
    expect(holdMenu(-1).map((e) => e.label)).toEqual(['5 minutes', '30 minutes', '2 hours', '1 day']);
    expect(holdMenu(1).map((e) => e.label)).toEqual(['5 minutes', '30 minutes', '2 hours', '1 day']);
  });

  it('each step moves the playhead by its time, and a day keeps the time of day', () => {
    const f = from();
    const back = holdMenu(-1).map((e) => jumpOutcome(f, e.jump));
    expect(back).toEqual([
      { kind: 'recorded', timeUs: f.playheadUs - 5 * MIN_US, clamped: false },
      { kind: 'recorded', timeUs: f.playheadUs - 30 * MIN_US, clamped: false },
      { kind: 'recorded', timeUs: f.playheadUs - 2 * HOUR_US, clamped: false },
      { kind: 'recorded', timeUs: at(2026, 12, 13, 11, 43, 15), clamped: false },
    ]);
    const forward = holdMenu(1).map((e) => jumpOutcome(f, e.jump));
    expect(forward.slice(0, 3)).toEqual([
      { kind: 'recorded', timeUs: f.playheadUs + 5 * MIN_US, clamped: false },
      { kind: 'recorded', timeUs: f.playheadUs + 30 * MIN_US, clamped: false },
      { kind: 'recorded', timeUs: f.playheadUs + 2 * HOUR_US, clamped: false },
    ]);
    // Mon 14 11:43:15 + 1 day is Tue 15 11:43:15, before now (14:00).
    expect(forward[3]).toEqual({ kind: 'recorded', timeUs: at(2026, 12, 15, 11, 43, 15), clamped: false });
  });

  it('+1 day from today goes live; −1 day from the oldest day stops at the oldest footage', () => {
    expect(jumpOutcome(from({ playheadUs: at(2026, 12, 15, 9) }), holdMenu(1)[3].jump)).toEqual({ kind: 'live' });
    expect(jumpOutcome(from({ playheadUs: at(2026, 12, 12, 20) }), holdMenu(-1)[3].jump)).toEqual({ kind: 'recorded', timeUs: OLDEST, clamped: true });
  });

  it('a press held 420 ms opens the menu; one let go sooner is a tap; a cancelled one is neither', () => {
    const clock = new FakeClock();
    const seen: string[] = [];
    const press = new HoldPress(clock, () => seen.push('tap'), () => seen.push('hold'));
    press.down();
    clock.advance(HOLD_MS - 1);
    expect(press.holding).toBe(true);
    press.up();
    expect(seen).toEqual(['tap']);
    press.down();
    clock.advance(HOLD_MS);
    expect(seen).toEqual(['tap', 'hold']);
    press.up();
    expect(seen).toEqual(['tap', 'hold']);
    press.down();
    clock.advance(100);
    press.cancel();
    clock.advance(1_000);
    press.up();
    expect(seen).toEqual(['tap', 'hold']);
    expect(clock.pending).toBe(0);
  });
});

describe('keys', () => {
  const key = (k: string, shift = false) => transportKey(k, shift);
  it.each([
    { k: 'ArrowLeft', shift: false, deltaUs: -10 * SEC_US },
    { k: 'ArrowRight', shift: false, deltaUs: 10 * SEC_US },
    { k: 'ArrowLeft', shift: true, deltaUs: -MIN_US },
    { k: 'ArrowRight', shift: true, deltaUs: MIN_US },
    { k: 'PageUp', shift: false, deltaUs: -HOUR_US },
    { k: 'PageDown', shift: false, deltaUs: HOUR_US },
    { k: 'r', shift: false, deltaUs: -30 * SEC_US },
  ])('$k (Shift $shift) jumps $deltaUs µs', ({ k, shift, deltaUs }) => {
    expect(key(k, shift)).toEqual({ kind: 'jump', jump: { kind: 'offset', deltaUs } });
    const f = from();
    expect(jumpOutcome(f, (key(k, shift) as { jump: Parameters<typeof jumpOutcome>[1] }).jump)).toEqual({ kind: 'recorded', timeUs: f.playheadUs + deltaUs, clamped: false });
  });

  it('Shift+PgUp and Shift+PgDn go to the previous and next day at the same time', () => {
    expect(key('PageUp', true)).toEqual({ kind: 'jump', jump: { kind: 'days', days: -1 } });
    expect(key('PageDown', true)).toEqual({ kind: 'jump', jump: { kind: 'days', days: 1 } });
    const f = from();
    expect(jumpOutcome(f, { kind: 'days', days: -1 })).toEqual({ kind: 'recorded', timeUs: at(2026, 12, 13, 11, 43, 15), clamped: false });
  });

  it('G, J K L, S and E; Shift with a letter is nothing', () => {
    expect(key('g')).toEqual({ kind: 'live' });
    expect([key('j'), key('k'), key('L')]).toEqual([{ kind: 'speed', direction: -1 }, { kind: 'speed', direction: 0 }, { kind: 'speed', direction: 1 }]);
    expect([key('s'), key('E')]).toEqual([{ kind: 'snapshot' }, { kind: 'save' }]);
    expect(key('S', true)).toBeNull();
    expect(key('x')).toBeNull();
    expect(key('ArrowUp')).toBeNull();
  });

  const event = (over: Partial<TransportKeyEvent> = {}): TransportKeyEvent => ({ key: 'ArrowLeft', shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, repeat: false, ...over });
  const on = (selector: string | null) => ({ closest: (s: string) => (selector !== null && s.split(', ').some((part) => part.startsWith(selector)) ? {} : null) });
  it('allows Shift only with the arrows and page keys, and nothing in a field, a menu or a dialog', () => {
    expect(transportKeyAllowed(event(), null)).toBe(true);
    expect(transportKeyAllowed(event({ shiftKey: true }), null)).toBe(true);
    expect(transportKeyAllowed(event({ key: 'PageDown', shiftKey: true }), null)).toBe(true);
    expect(transportKeyAllowed(event({ key: 's', shiftKey: true }), null)).toBe(false);
    expect(transportKeyAllowed(event({ altKey: true }), null)).toBe(false);
    expect(transportKeyAllowed(event({ metaKey: true }), null)).toBe(false);
    expect(transportKeyAllowed(event({ repeat: true }), null)).toBe(false);
    expect(transportKeyAllowed(event({ defaultPrevented: true }), null)).toBe(false);
    expect(transportKeyAllowed(event(), on('input'))).toBe(false);
    expect(transportKeyAllowed(event(), on('[role="menu"]'))).toBe(false);
    expect(transportKeyAllowed(event(), on('[role="dialog"]'))).toBe(false);
    expect(transportKeyAllowed(event(), on(null))).toBe(true);
  });
});

describe('the day control', () => {
  it('names the day of the picture, and live names today', () => {
    expect(dayControl(from()).label).toBe('Yesterday');
    expect(dayControl(from({ live: true })).label).toBe('Today');
    expect(dayControl(from({ playheadUs: at(2026, 12, 12, 10) })).label).toBe('Sat 12 Dec');
  });

  it('‹ leads somewhere only when an earlier day has footage; › only away from live', () => {
    expect(dayControl(from())).toMatchObject({ previous: true, next: true });
    expect(dayControl(from({ live: true }))).toMatchObject({ previous: true, next: false });
    // The oldest footage is on Sat 12: from that day there is no earlier one.
    expect(dayControl(from({ playheadUs: at(2026, 12, 12, 20) }))).toMatchObject({ previous: false, next: true });
    expect(dayControl(from({ playheadUs: at(2026, 12, 13, 0, 0, 1) }))).toMatchObject({ previous: true });
    expect(dayControl(from({ earliestUs: null, playheadUs: at(2026, 12, 12, 20) }))).toMatchObject({ previous: true });
  });

  it('‹ › keep the time of day across a change of clocks (London, 29 March 2026)', () => {
    const before = localDateTimeToUtcUs({ year: 2026, month: 3, day: 28 }, 11, 43, 15, tz);
    const after = jumpOutcome(from({ playheadUs: before, earliestUs: null, nowUs: at(2026, 4, 1, 12) }), { kind: 'days', days: 1 });
    expect(after).toMatchObject({ kind: 'recorded' });
    expect(formatTime((after as { timeUs: number }).timeUs, tz, true)).toBe('11:43:15');
    expect((after as { timeUs: number }).timeUs - before).toBe(23 * HOUR_US);
  });
});

describe('the calendar', () => {
  it('offers the last 30 days in weeks from Monday, with the rest of this week in the future', () => {
    const c = calendar(from());
    expect(c.range).toBe('16 Nov – 15 Dec');
    const days = c.weeks.flat();
    // Mon 16 Nov 2026 is a Monday: no blank before it; Tue 15 Dec ends the 30, and Wed 16 to Sun 20 are future.
    expect(days[0]?.key).toBe('2026-11-16');
    expect(c.weeks.every((week) => week.length === 7)).toBe(true);
    expect(days.filter((d) => d !== null && d.state !== 'future')).toHaveLength(30);
    expect(days.filter((d) => d?.state === 'future').map((d) => d!.day)).toEqual([16, 17, 18, 19, 20]);
    expect(days.find((d) => d?.today)?.key).toBe('2026-12-15');
  });

  it('greys the days before the oldest footage, keeps the oldest day, and marks the picture’s day', () => {
    const days = calendar(from()).weeks.flat().filter((d) => d !== null);
    expect(days.filter((d) => d.state === 'before-oldest').at(-1)?.key).toBe('2026-12-11');
    expect(days.find((d) => d.key === '2026-12-12')?.state).toBe('available');
    expect(days.filter((d) => d.current).map((d) => d.key)).toEqual(['2026-12-14']);
    expect(days.find((d) => d.key === '2026-12-12')?.label).toBe('Sat 12 Dec');
  });

  it('starts the first week on a Monday with blanks before the 30 days', () => {
    // Thu 10 Dec 2026: the 30 days begin on Wed 11 Nov.
    const c = calendar(from({ nowUs: at(2026, 12, 10, 12), earliestUs: null, live: true }));
    expect(c.weeks[0].slice(0, 2)).toEqual([null, null]);
    expect(c.weeks[0][2]?.key).toBe('2026-11-11');
    expect(c.weeks.flat().every((d) => d === null || d.state !== 'before-oldest')).toBe(true);
  });

  it('the oldest footage known: the coverage loaded, else the footage mirror (panel not yet up); clips use the main stream’s', () => {
    const S = 1_000_000;
    const loaded = (earliestUs: number | null, mainEarliestUs: number | null = earliestUs) => ({ earliestUs, mainEarliestUs });
    expect(knownOldest(loaded(OLDEST), null)).toEqual({ anyUs: OLDEST, mainUs: OLDEST, mainAbsent: false });
    // Panel down: no coverage yet, the mirror's entry gives both.
    const main = { earliest_us: OLDEST + 60 * S, rewrites: 0 };
    const sub = { earliest_us: OLDEST - 3600 * S, rewrites: 0 };
    expect(knownOldest(loaded(null), { main, sub })).toEqual({ anyUs: OLDEST - 3600 * S, mainUs: OLDEST + 60 * S, mainAbsent: false });
    // An older sub stream sets the oldest footage, but never the oldest a clip (main) can start at.
    expect(knownOldest(loaded(OLDEST - 3600 * S, OLDEST + 60 * S), { main, sub })).toEqual({ anyUs: OLDEST - 3600 * S, mainUs: OLDEST + 60 * S, mainAbsent: false });
    expect(knownOldest(loaded(null), { main: null, sub })).toEqual({ anyUs: OLDEST - 3600 * S, mainUs: null, mainAbsent: true });
    expect(knownOldest(loaded(null), null)).toEqual({ anyUs: null, mainUs: null, mainAbsent: false });
    // No footage mirror on this server: coverage's own per-stream oldest, sub from 08:00 and main
    // from 09:30, keeps a clip at 09:00 on main footage.
    expect(knownOldest(loaded(OLDEST - 5400 * S, OLDEST), null)).toEqual({ anyUs: OLDEST - 5400 * S, mainUs: OLDEST, mainAbsent: false });
  });

  it('picking a day keeps the time of day, stops at the oldest footage, and goes live past now', () => {
    const f = from();
    expect(calendarOutcome(f, '2026-12-13')).toEqual({ kind: 'recorded', timeUs: at(2026, 12, 13, 11, 43, 15), clamped: false });
    expect(calendarOutcome(f, '2026-12-12')).toEqual({ kind: 'recorded', timeUs: at(2026, 12, 12, 11, 43, 15), clamped: false });
    expect(calendarOutcome(from({ playheadUs: at(2026, 12, 14, 8) }), '2026-12-12')).toEqual({ kind: 'recorded', timeUs: OLDEST, clamped: true });
    expect(calendarOutcome(f, '2026-12-15')).toEqual({ kind: 'recorded', timeUs: at(2026, 12, 15, 11, 43, 15), clamped: false });
    expect(calendarOutcome(from({ playheadUs: at(2026, 12, 13, 18) }), '2026-12-15')).toEqual({ kind: 'live' });
    // The day already shown: nothing (a seek to the same time would interrupt play).
    expect(calendarOutcome(f, '2026-12-14')).toEqual({ kind: 'none' });
    expect(calendarOutcome(from({ live: true }), '2026-12-15')).toEqual({ kind: 'none' });
    expect(calendarOutcome(from({ live: true }), '2026-12-14')).toEqual({ kind: 'recorded', timeUs: at(2026, 12, 14, 14), clamped: false });
  });
});
