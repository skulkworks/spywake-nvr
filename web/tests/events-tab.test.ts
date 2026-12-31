import { describe, expect, it } from 'vitest';
import activityDaysFixture from '../../crates/sw-api/fixtures/activity-days.json';
import type { ActivityDays, ActivityDaysQuery, IncidentItem } from '../src/lib/sw/api';
import { DayCounts } from '../src/ui/events/counts';
import { LiveIncidents } from '../src/ui/events/live';
import { todayCountFor, type TabTimers } from '../src/ui/events-tab';
import type { SessionEvents } from '../src/ui/session';
import { localDaySpan } from '../src/ui/timeline/days';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { FakeClock, FakeFetch, FakeMirror, flush, INFO } from './events-fakes';

const ZONE = INFO.timezone;
const at = (day: number, hour: number) => localDateTimeToUtcUs({ year: 2026, month: 12, day }, hour, 0, 0, ZONE);

/** Interval timers and the page's visibility, driven by the test. */
class FakeTabTimers implements TabTimers {
  hidden = false;
  readonly intervals = new Map<number, () => void>();
  private next = 0;
  private listeners = new Set<() => void>();
  every(_ms: number, run: () => void): () => void {
    const id = ++this.next;
    this.intervals.set(id, run);
    return () => { this.intervals.delete(id); };
  }
  isHidden(): boolean { return this.hidden; }
  onVisibility(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }
  setHidden(hidden: boolean) {
    this.hidden = hidden;
    for (const listener of [...this.listeners]) listener();
  }
  tick() { for (const run of [...this.intervals.values()]) run(); }
}

function setup() {
  const clock = new FakeClock();
  const live = new LiveIncidents({ info: INFO, fetchIncident: new FakeFetch<string, IncidentItem>('IncidentItem').fetch, clock });
  live.setMirror(new FakeMirror().state);
  const fetchDays = new FakeFetch<ActivityDaysQuery, ActivityDays>('ActivityDays');
  const events = { dayCounts: () => new DayCounts({ live, fetchDays: fetchDays.fetch, clock }) } as unknown as SessionEvents;
  return { events, fetchDays };
}

describe('today’s count on the Events tab', () => {
  it('checks for a new day only while the page is shown, and at once when it is shown again', () => {
    const s = setup();
    const timers = new FakeTabTimers();
    let now = at(15, 23);
    const counts: (number | null)[] = [];
    const stop = todayCountFor(s.events, ZONE, () => now, (count) => counts.push(count), 'faint', timers);
    expect(s.fetchDays.calls.map((call) => [call.query.from, call.query.to])).toEqual([['2026-12-15', '2026-12-15']]);
    expect(timers.intervals.size).toBe(1);
    timers.setHidden(true);
    expect(timers.intervals.size).toBe(0);
    now = at(16, 1);
    timers.setHidden(false);
    // Shown again after midnight: today is the new day at once, and the check runs again.
    expect(s.fetchDays.calls.map((call) => call.query.from)).toEqual(['2026-12-15', '2026-12-16']);
    expect(timers.intervals.size).toBe(1);
    stop();
    expect(timers.intervals.size).toBe(0);
    expect(counts.at(-1)).toBeNull();
  });

  it('counts what the browser lists by default: object and left-object incidents, and plain motion too when it is listed', () => {
    for (const [setting, kinds] of [
      ['faint', 'left_object,object,object_removed'],
      ['hidden', 'left_object,object,object_removed'],
      ['listed', 'left_object,motion,object,object_removed'],
    ] as const) {
      const s = setup();
      const stop = todayCountFor(s.events, ZONE, () => at(15, 9), () => {}, setting, new FakeTabTimers());
      expect(s.fetchDays.calls.map((call) => call.query.kinds), setting).toEqual([kinds]);
      stop();
    }
  });

  it('starts paused when the page is hidden', () => {
    const s = setup();
    const timers = new FakeTabTimers();
    timers.hidden = true;
    const stop = todayCountFor(s.events, ZONE, () => at(15, 9), () => {}, 'faint', timers);
    expect(timers.intervals.size).toBe(0);
    stop();
  });

  it('includes camera in kinds when camera events are supported', () => {
    for (const [setting, kinds] of [
      ['faint', 'camera,left_object,object,object_removed'],
      ['hidden', 'camera,left_object,object,object_removed'],
      ['listed', 'camera,left_object,motion,object,object_removed'],
    ] as const) {
      const s = setup();
      const stop = todayCountFor(s.events, ZONE, () => at(15, 9), () => {}, setting, new FakeTabTimers(), true);
      expect(s.fetchDays.calls.map((call) => call.query.kinds), setting).toEqual([kinds]);
      stop();
    }
  });

  it('is one count for the sign-in, whoever shows it: a second asks for nothing, knows it at once, and the last one out stops it', async () => {
    const s = setup();
    const timers = new FakeTabTimers();
    const seen: Record<string, (number | null)[]> = { frame: [], camera: [] };
    const show = (who: string, setting: 'faint' | 'listed' = 'faint') =>
      todayCountFor(s.events, ZONE, () => at(15, 9), (count) => seen[who].push(count), setting, timers);
    const frame = show('frame');
    const day = localDaySpan('2026-12-15', ZONE);
    s.fetchDays.ok(0, { tz: ZONE, days: [{ ...activityDaysFixture.days[0], date: '2026-12-15', start_us: day.startUs, end_us: day.endUs, count: 7 }] } as ActivityDays);
    await flush();
    expect(seen.frame.at(-1)).toBe(7);
    const camera = show('camera');
    expect(seen.camera).toEqual([7]);
    expect(s.fetchDays.calls).toHaveLength(1);
    expect(timers.intervals.size).toBe(1);
    frame();
    frame();
    expect(seen.frame.at(-1)).toBeNull();
    expect(seen.camera).toEqual([7]);
    expect(timers.intervals.size).toBe(1);
    // Another setting is another count.
    const listed = show('frame', 'listed');
    expect(s.fetchDays.calls).toHaveLength(2);
    listed();
    camera();
    expect(timers.intervals.size).toBe(0);
  });
});
