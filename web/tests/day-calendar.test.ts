// "Go to a day" against the worked examples every client shares (the apps' `DayGridTests` reads the same file): the
// same now, picture and oldest footage must give the same days, in the same words.
import { readFileSync } from 'node:fs';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import { calendar, todayButton } from '../src/ui/camera-transport';
import DayCalendar from '../src/ui/timeline/DayCalendar.svelte';
import { formatDayLabel } from '../src/ui/timeline/timezone';

type Case = {
  name: string; zone: string; now: string; picture: string | null; oldest: string | null;
  range: string; oldestDay: string | null; first: string; todayButton: boolean; weeks: string[][];
};
const { cases } = JSON.parse(readFileSync(new URL('../../shared-fixtures/day-calendar.json', import.meta.url), 'utf8')) as { cases: Case[] };

const us = (iso: string) => Date.parse(iso) * 1000;
const STATES = { available: '', 'before-oldest': '-', future: '+' } as const;

describe('the shared examples of “Go to a day”', () => {
  it('are all there', () => { expect(cases).toHaveLength(6); });

  it.each(cases)('$name', (c) => {
    const nowUs = us(c.now);
    const earliestUs = c.oldest === null ? null : us(c.oldest);
    const { range, weeks } = calendar({ live: c.picture === null, playheadUs: us(c.picture ?? c.now), nowUs, earliestUs, timeZone: c.zone });
    expect(weeks.map((week) => week.map((d) => (d ? `${d.day}${STATES[d.state]}${d.current ? '*' : ''}${d.today ? '=' : ''}` : '')))).toEqual(c.weeks);
    expect(range).toBe(c.range);
    expect(weeks.flat().find((d) => d !== null)?.label).toBe(c.first);
    expect(earliestUs === null ? null : formatDayLabel(earliestUs, nowUs, c.zone)).toBe(c.oldestDay);
  });
});

// 26 December 2026: the panel said "Go to a day" where a button back to today is of more use.
describe('the Today button of the calendar', () => {
  it.each(cases)('$name', (c) => {
    const month = calendar({ live: c.picture === null, playheadUs: us(c.picture ?? c.now), nowUs: us(c.now), earliestUs: c.oldest === null ? null : us(c.oldest), timeZone: c.zone });
    for (const away of [false, true]) {
      const { body } = render(DayCalendar, { props: { calendar: month, oldest: '', away, onpick: () => undefined } });
      expect(body).not.toContain('Go to a day');
      const button = body.match(/<button[^>]*data-cal-today[^>]*>Today<\/button>/)?.[0];
      expect(button).toBeDefined();
      // Moved away from the picture, the hours in view come back with its own day.
      expect(!/ disabled/.test(button!)).toBe(away || c.todayButton);
    }
    expect(todayButton(month)?.day).toBe(month.weeks.flat().find((d) => d?.today));
  });

  it('picks today as its cell does', () => {
    const source = readFileSync(new URL('../src/ui/timeline/DayCalendar.svelte', import.meta.url), 'utf8');
    expect(source).toContain('onclick={() => onpick(today.day.key)}>Today</button>');
    expect(source).toContain('onclick={() => onpick(cell.key)}');
  });
});
