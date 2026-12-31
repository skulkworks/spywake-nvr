import { describe, expect, it } from 'vitest';
import type { Activity, ActivityQuery, IncidentItem } from '../src/lib/sw/api';
import { ActivityBuckets, type ActivityBucketsQuery } from '../src/ui/events/counts';
import { LiveIncidents } from '../src/ui/events/live';
import { daysInInterval } from '../src/ui/timeline/days';
import { activityResolutionUs, overviewRange, panOverview, zoomOverview, type OverviewView } from '../src/ui/timeline/overview';
import { SettledActivityQuery } from '../src/ui/timeline/overview-activity';
import { OVERVIEW_SETTLE_MS } from '../src/ui/timeline/overview-loader';
import { DAY_US, HOUR_US, SEC_US } from '../src/ui/timeline/units';
import { FakeClock, FakeFetch, FakeMirror, INFO } from './events-fakes';

const WIDTH = 1400;
const NOW = Date.parse('2026-11-12T05:00:00Z') * 1_000;
const CAMERAS = Array.from({ length: 6 }, (_, i) => `00000000-0000-4000-8000-${String(i + 20).padStart(12, '0')}`);

function setup() {
  const clock = new FakeClock();
  const live = new LiveIncidents({ info: INFO, fetchIncident: new FakeFetch<string, IncidentItem>('IncidentItem').fetch, clock, random: () => 0 });
  live.setMirror(new FakeMirror().state);
  const fetch = new FakeFetch<ActivityQuery, Activity>('Activity');
  const buckets = new ActivityBuckets({ live, fetchActivity: fetch.fetch, clock, random: () => 0 });
  const settled = new SettledActivityQuery(buckets, clock);
  const queryFor = (view: OverviewView): ActivityBucketsQuery => {
    const range = overviewRange(view, NOW);
    return { cameras: CAMERAS, filter: { kinds: ['object'] }, startUs: range.startUs, endUs: Math.min(range.endUs, NOW + SEC_US), resolutionUs: activityResolutionUs(view.spanUs, WIDTH) };
  };
  return { clock, fetch, settled, queryFor };
}

describe('SettledActivityQuery', () => {
  it('asks at once for the first view, then nothing while the slider is dragged and the view panned, then once per day of where it settles', () => {
    const t = setup();
    let view: OverviewView = { spanUs: HOUR_US, endUs: null };
    t.settled.set(t.queryFor(view));
    // The first view asks at once: one local day.
    expect(t.fetch.calls).toHaveLength(1);
    expect(t.fetch.calls[0].query.cameras).toBe(CAMERAS.join(','));
    // The slider dragged from 1 h to 24 h, a step every 16 ms, through every bucket length.
    for (let i = 1; i <= 40; i++) {
      view = zoomOverview(view, HOUR_US * 24 ** (i / 40), NOW);
      t.settled.set(t.queryFor(view));
      t.clock.advance(16);
    }
    // Then panned two days back across midnights, a step every 16 ms.
    for (let i = 1; i <= 24; i++) {
      view = panOverview(view, -2 * HOUR_US, NOW);
      t.settled.set(t.queryFor(view));
      t.clock.advance(16);
    }
    expect(t.fetch.calls).toHaveLength(1);
    // Once still, it asks for the days where it came to rest, one request each (at most two out at once).
    t.clock.advance(OVERVIEW_SETTLE_MS);
    const query = t.queryFor(view);
    const days = daysInInterval(query.startUs, query.endUs, INFO.timezone);
    expect(days.length).toBeGreaterThanOrEqual(2);
    expect(t.fetch.calls.length - 1).toBe(Math.min(2, days.length));
    for (const call of t.fetch.calls.slice(1)) expect(call.query.resolution_us).toBe(activityResolutionUs(view.spanUs, WIDTH));
    expect(view.spanUs).toBe(DAY_US);
  });

  it('sends a change of cameras at once (the hold for a grants change), and cancels the one waiting', () => {
    const t = setup();
    const view: OverviewView = { spanUs: HOUR_US, endUs: null };
    t.settled.set(t.queryFor(view));
    t.settled.set(t.queryFor({ spanUs: DAY_US, endUs: null }));
    t.settled.set({ ...t.queryFor(view), cameras: [] });
    // At once, before the clock moves: the request out is aborted and the held query names no camera.
    expect(t.fetch.calls).toHaveLength(1);
    expect(t.fetch.calls[0].signal.aborted).toBe(true);
    t.clock.advance(OVERVIEW_SETTLE_MS * 2);
    // Nothing more: the 24 h query waiting was dropped.
    expect(t.fetch.calls).toHaveLength(1);
  });

  it('replaces the query at once when the playable cameras change while a view change waits to settle', () => {
    const t = setup();
    let view: OverviewView = { spanUs: HOUR_US, endUs: null };
    t.settled.set(t.queryFor(view));
    expect(t.fetch.calls).toHaveLength(1);
    // A pan waits to settle; then a visibility refresh drops one camera.
    view = panOverview(view, -2 * DAY_US, NOW);
    t.settled.set(t.queryFor(view));
    const fewer = CAMERAS.slice(1);
    t.settled.set({ ...t.queryFor(view), cameras: fewer });
    // Before the clock moves: the request naming the dropped camera is aborted, and its replacement is out.
    expect(t.fetch.calls[0].signal.aborted).toBe(true);
    expect(t.fetch.calls.length).toBeGreaterThan(1);
    for (const call of t.fetch.calls.slice(1)) expect(call.query.cameras).toBe(fewer.join(','));
    const out = t.fetch.calls.length;
    // Nothing waits behind it: the pan was part of the same query.
    t.clock.advance(OVERVIEW_SETTLE_MS * 2);
    expect(t.fetch.calls).toHaveLength(out);
  });
});
