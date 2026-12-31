import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Rerun, RerunDay } from '../src/lib/sw/api';
import { about, backTo, daysOf, eligible, Looks, lookOf, lookWords, range, willTake } from '../src/ui/settings/look-again';

const zone = 'Europe/London';
const us = (iso: string) => Date.parse(iso) * 1000;
const HOUR = 3_600_000_000;
const now = us('2026-12-28T12:00:00Z');
const day = (date: string, hours: number): RerunDay =>
  ({ day: date, start_us: us(`${date}T00:00:00Z`), end_us: us(`${date}T00:00:00Z`) + 24 * HOUR, video_us: hours * HOUR, takes_s: hours * 600 });
const days = [day('2026-12-28', 6), day('2026-12-27', 3), day('2026-11-30', 1)];

const look = (over: Partial<Rerun> = {}): Rerun => ({
  id: 'a', state: 'running', camera_ids: ['c'], start_us: us('2026-12-24T00:00:00Z'), end_us: us('2026-12-28T00:00:00Z'), made_us: now, ended_us: null,
  model: 'rf-detr-medium-ane@2026.12.3', total_us: 100, done_us: 40, left_s: 3000, added: 3, unread_days: 0, ...over,
});

describe('looking again at kept video', () => {
  it('says how far back it can go and how long that takes', () => {
    expect(backTo(days, now, zone).map((d) => d.label)).toEqual(['Today', 'Yesterday', '30 November, everything there is']);
    expect(willTake(days, days[2]!.start_us)).toBe('Those 3 days have 10 hours of video. It takes about 2 hours, longer while the cameras need the detector: they always come first.');
    expect(willTake(days, days[0]!.start_us)).toContain('That day has 6 hours of video. It takes about 1 hour,');
    expect(range(days, days[1]!.start_us)).toEqual({ start_us: days[1]!.start_us, end_us: days[0]!.end_us });
    // After a new model, only what the old one saw.
    expect(eligible(days, us('2026-12-27T15:00:00Z')).map((d) => d.day)).toEqual(['2026-12-27', '2026-11-30']);
    expect([20, 3000, 3700, 7000, 200_000].map(about)).toEqual(['1 minute', '50 minutes', '1 hour', '2 hours', '2 days']);
  });

  it('says how it stands', () => {
    const says = (over: Partial<Rerun>) => lookWords(look(over), zone);
    expect(says({})).toBe('24 to 27 December: 40% done, 3 events added. About 50 minutes left.');
    expect(says({ added: 0, done_us: 0 })).toBe('24 to 27 December: 0% done, nothing new yet.');
    expect(says({ state: 'paused', camera_ids: ['c', 'd'] })).toBe('Paused. 24 to 27 December of 2 cameras: 40% done, 3 events added.');
    expect(says({ state: 'waiting', reason: 'cameras' })).toMatch(/^Waiting: the cameras need the detector\. 24 to/);
    expect(says({ state: 'waiting', reason: 'check' })).toMatch(/^Waiting: a check of a day goes first\./);
    expect(says({ state: 'finished', added: 1 })).toBe('1 event added from 24 to 27 December with RF-DETR Medium.');
    expect(says({ state: 'finished', added: 0, unread_days: 1 })).toBe('No new events from 24 to 27 December with RF-DETR Medium. 1 day of video couldn’t be read.');
    expect(says({ state: 'stopped' })).toBe('3 events added from 24 to 27 December with RF-DETR Medium. It was stopped before the end.');
    expect(daysOf({ start_us: us('2026-12-27T00:00:00Z'), end_us: us('2026-12-27T20:00:00Z') }, zone)).toBe('27 December');
    expect(daysOf({ start_us: us('2026-11-28T00:00:00Z'), end_us: us('2026-12-04T00:00:00Z') }, zone)).toBe('28 November to 3 December');
  });

  it('tells a camera’s page of its own, and the Detection page of those of several', () => {
    const [mine, all, old] = [look({ id: 'mine', state: 'finished' }), look({ id: 'all', camera_ids: ['c', 'd'], state: 'finished' }), look({ id: 'old', state: 'paused' })];
    expect(lookOf([all, mine, old], 'c', 2)?.id).toBe('old');
    expect(lookOf([mine, all], 'c', 2)?.id).toBe('mine');
    expect(lookOf([mine, all], 'd', 2)?.id).toBe('all');
    expect(lookOf([mine, all], null, 2)?.id).toBe('all');
    expect(lookOf([mine], null, 2)).toBeNull();
    // With one camera, that one is all of them.
    expect(lookOf([mine], null, 1)?.id).toBe('mine');
  });
});

describe('following it', () => {
  afterEach(() => { vi.useRealTimers(); });

  it('reads often while it goes on, seldom after, and never once the page is gone', async () => {
    vi.useFakeTimers();
    let state: Rerun['state'] = 'running';
    const reads: string[] = [];
    const looks = new Looks({ looksAgain: async () => { reads.push(state); return { ok: true, value: { items: [look({ state })], offer: null } } as never; } }, () => {}, 10, 1000);
    await looks.read();
    await vi.advanceTimersByTimeAsync(35);
    expect(reads).toHaveLength(4);
    state = 'finished';
    await vi.advanceTimersByTimeAsync(900);
    expect(reads.filter((s) => s === 'finished')).toHaveLength(1);
    looks.end();
    await vi.advanceTimersByTimeAsync(5000);
    expect(reads).toHaveLength(5);
  });
});
