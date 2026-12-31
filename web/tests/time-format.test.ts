import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { madeAt } from '../src/ui/settings/people';
import { intervalsWords, timesWords } from '../src/ui/settings/notifications';
import { formatClock } from '../src/ui/tile-state';
import { clockText, minuteText, onTimeFormat, parseMinute, setTimeFormat, timeFormat } from '../src/ui/time-format';
import { overviewRangeLabel } from '../src/ui/timeline/overview';
import { timelineTicks } from '../src/ui/timeline/ticks';
import { formatTime, localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US } from '../src/ui/timeline/units';

const ZONE = 'America/Boise';
const DAY = { year: 2026, month: 12, day: 13 };
const at = (hour: number, minute = 0, second = 0) => localDateTimeToUtcUs(DAY, hour, minute, second, ZONE);
/** The page's space before AM and PM never wraps; the expectations here are written with a plain one. */
const plain = (text: string) => text.replaceAll('\u00a0', ' ');

/** Code that asks the browser for an hour of the day, or for its own time field. */
const ASKS_FOR_HOURS = /toLocaleTimeString|toTimeString|timeStyle|hourCycle|hour12|\bhour['"]?\s*:\s*['"`](?:2-digit|numeric)['"`]|\btype\s*=\s*\{?\s*['"`](?:time|datetime-local)['"`]|\bget(?:UTC)?Hours\s*\(/;

afterEach(() => setTimeFormat(null));

describe('the time format', () => {
  it('is 24-hour until the server says 12-hour, and for anything it doesn’t know', () => {
    expect(timeFormat()).toBe('24h');
    setTimeFormat('12h');
    expect(timeFormat()).toBe('12h');
    for (const other of [undefined, null, '24h', '36h', '']) {
      setTimeFormat('12h');
      setTimeFormat(other);
      expect(timeFormat(), String(other)).toBe('24h');
    }
  });

  it('writes a time of day both ways', () => {
    // The apps' ClockFormatTests read the same ones.
    const { times } = JSON.parse(readFileSync(new URL('../../shared-fixtures/clock.json', import.meta.url), 'utf8')) as { times: { at: [number, number, number?]; '24h': string; '12h': string }[] };
    for (const { at: [hour, minute, second = null], ...says } of times) {
      expect(clockText(hour, minute, second, '24h')).toBe(says['24h']);
      expect(plain(clockText(hour, minute, second, '12h'))).toBe(says['12h']);
    }
    expect(clockText(15, 4, 5)).toBe('15:04:05');
    expect(clockText(15, 4, 5, '12h')).toBe('3:04:05\u00a0PM');
    expect(minuteText(1_440)).toBe('00:00');
  });

  it('reads a time typed either way, whichever is set', () => {
    for (const [typed, minute] of [
      ['22:30', 1_350], ['2230', 1_350], ['0930 pm', 1_290], ['22', 1_320], ['6:05', 365], ['06:05', 365], ['0:00', 0],
      ['10:30 pm', 1_350], ['10:30\u00a0PM', 1_350], ['10pm', 1_320], ['10 p', 1_320], ['10:30 A', 630], ['10:30 P.M.', 1_350], ['12 am', 0], ['12:15 a.m.', 15], ['12 PM', 720], [' 7.45 ', 465],
    ] as const) expect(parseMinute(typed), typed).toBe(minute);
    for (const typed of ['', 'noon', '24:00', '12:60', '13 pm', '0 am', '1:2', '-1:00',
      '10:30 a..', '10 p..', '10:30 am.', '10:30 a.m', '10:30 a.', '10 .m.', '123', '005', '930', '930 pm', '1:230', '12345']) expect(parseMinute(typed), typed).toBeNull();
    for (const format of ['24h', '12h']) {
      setTimeFormat(format);
      for (let minute = 0; minute < 1_440; minute += 7) expect(parseMinute(minuteText(minute))).toBe(minute);
    }
  });

  it('tells its listeners of a change only, until they stop', () => {
    const heard: string[] = [];
    const off = onTimeFormat(() => heard.push(timeFormat()));
    setTimeFormat('24h');
    setTimeFormat('12h');
    setTimeFormat('12h');
    setTimeFormat('24h');
    off();
    setTimeFormat('12h');
    expect(heard).toEqual(['12h', '24h']);
  });

  it('is followed by every place that writes a time of day', () => {
    const night = { days: ['mon', 'tue', 'wed', 'thu', 'fri'] as const, start: 1_320, end: 360 };
    const view = { startUs: at(12), endUs: at(16), spanUs: 4 * HOUR_US, widthPx: 400, playheadUs: at(15) };
    const written = () => [
      formatTime(at(15, 4, 5), ZONE), formatTime(at(15, 4, 5), ZONE, true),
      formatClock(at(15, 4) / 1_000, at(16) / 1_000, ZONE), formatClock(at(15, 4) / 1_000, at(16) / 1_000 + 86_400_000, ZONE),
      madeAt(at(15, 4, 5), ZONE), timesWords({ ...night, days: [...night.days] }),
      intervalsWords([{ day: 'sat', start_minute: 600, end_minute: 1_440 }]),
      overviewRangeLabel({ startUs: at(12), endUs: at(15) }, true, at(15), ZONE),
      timelineTicks(view as never, ZONE).map((tick) => tick.label).join(' '),
    ].map(plain);
    expect(written()).toEqual(['15:04', '15:04:05', '15:04', '13 Dec 15:04', '13 Dec at 15:04:05', 'Mon–Fri 22:00 – 06:00',
      'Sat 10:00 – 00:00', 'Today 12:00 – now', '12:00 13:00 14:00 15:00 16:00']);
    setTimeFormat('12h');
    expect(written()).toEqual(['3:04 PM', '3:04:05 PM', '3:04 PM', '13 Dec 3:04 PM', '13 Dec at 3:04:05 PM', 'Mon–Fri 10:00 PM – 6:00 AM',
      'Sat 10:00 AM – 12:00 AM', 'Today 12:00 PM – now', '12:00 PM 1:00 PM 2:00 PM 3:00 PM 4:00 PM']);
  });

  it('writes a time in UTC, never in the browser’s zone, when the server’s zone isn’t known', () => {
    const was = process.env.TZ;
    try {
      process.env.TZ = 'America/Los_Angeles';
      const us = Date.UTC(2026, 11, 16, 2, 32, 5) * 1_000;
      for (const zone of [undefined, '', 'Not/AZone']) expect(madeAt(us, zone), String(zone)).toBe('16 Dec at 02:32:05');
    } finally {
      if (was === undefined) delete process.env.TZ; else process.env.TZ = was;
    }
  });

  it('is the only way the page writes one: nothing else asks the browser for hours', () => {
    const src = join(import.meta.dirname, '../src');
    // Where hours are read as numbers to work out a day, never shown; and the diagnostics page, which is all in UTC.
    const allowed = ['ui/timeline/timezone.ts', 'ui/tile-state.ts', 'Recordings.svelte', 'ui/time-format.ts'];
    const found = readdirSync(src, { recursive: true, encoding: 'utf8' })
      .filter((file) => /\.(ts|svelte)$/.test(file) && !allowed.includes(file.replaceAll('\\', '/')))
      .filter((file) => ASKS_FOR_HOURS.test(readFileSync(join(src, file), 'utf8')));
    expect(found).toEqual([]);
    // However it is written.
    for (const code of [`{ hour: "2-digit" }`, `{ hour:'numeric' }`, `{ 'hour': '2-digit' }`, `at.getHours()`, `at.getUTCHours ()`, `<input type='time' />`, `<input type={"time"} />`,
      `<input type="datetime-local" />`, `at.toLocaleTimeString()`, `{ timeStyle: 'short' }`, `{ hour12: true }`]) expect(code).toMatch(ASKS_FOR_HOURS);
    for (const code of [`{ hour: 9 }`, `hour: number`, `<input type="text" />`, `{ type: 'timeline' }`]) expect(code).not.toMatch(ASKS_FOR_HOURS);
  });
});
