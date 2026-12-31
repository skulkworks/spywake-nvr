import { describe, expect, it } from 'vitest';
import {
  overviewDayUs, placeOverviewCard,
  activityResolutionUs,
  cameraGroups,
  coverageResolutionUs,
  coverageWindowFor,
  densityAlpha,
  densityBins,
  offlineTailFrom,
  OVERVIEW_DEFAULT_SPAN_US,
  OVERVIEW_FUTURE_FRACTION,
  OVERVIEW_HISTORY_US,
  OVERVIEW_SPAN_MAX_US,
  OVERVIEW_SPAN_MIN_US,
  overviewCard,
  overviewHit,
  overviewTimeAt,
  overviewRange,
  overviewRangeLabel,
  overviewSliderToSpan,
  overviewSpanToSlider,
  panOverview,
  rowCoverageAt,
  rowStretches,
  windowServes,
  zoomOverview,
  type DensityBin,
  type DensityClass,
  type RowCoverage,
  type RowFootage,
} from '../src/ui/timeline/overview';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';

const us = (iso: string): number => Date.parse(iso) * 1_000;
const ZONE = 'Europe/London';
const NOW = us('2026-12-16T12:00:00Z');
const CLASS_OF = (code: number): DensityClass => (({ 1: 'person', 2: 'vehicle', 3: 'animal' }) as Record<number, DensityClass>)[code] ?? 'unknown';

describe('the view', () => {
  it('opens on the last 24 hours, ending a little past now while it follows now', () => {
    expect(OVERVIEW_DEFAULT_SPAN_US).toBe(DAY_US);
    const range = overviewRange({ spanUs: DAY_US, endUs: null }, NOW);
    expect(range.endUs).toBe(NOW + DAY_US * OVERVIEW_FUTURE_FRACTION);
    expect(range.startUs).toBe(range.endUs - DAY_US);
  });

  it('keeps a panned end where it was', () => {
    const end = NOW - 3 * HOUR_US;
    expect(overviewRange({ spanUs: HOUR_US, endUs: end }, NOW)).toEqual({ startUs: end - HOUR_US, endUs: end });
  });

  it('maps the slider from 24 h on the left to 1 h on the right on a logarithmic scale, both ways', () => {
    expect(overviewSliderToSpan(0)).toBe(OVERVIEW_SPAN_MAX_US);
    expect(overviewSliderToSpan(1000)).toBe(OVERVIEW_SPAN_MIN_US);
    // The middle of the slider is the geometric mean: about 4 h 54 m.
    expect(Math.abs(overviewSliderToSpan(500) - Math.sqrt(HOUR_US * DAY_US))).toBeLessThan(SEC_US);
    for (const span of [HOUR_US, 2 * HOUR_US, 6 * HOUR_US, DAY_US]) {
      expect(Math.abs(overviewSliderToSpan(overviewSpanToSlider(span)) - span) / span).toBeLessThan(0.005);
    }
    expect(overviewSliderToSpan(-5)).toBe(OVERVIEW_SPAN_MAX_US);
    expect(overviewSliderToSpan(5000)).toBe(OVERVIEW_SPAN_MIN_US);
  });

  it('pans into the past and follows now again once the end reaches it', () => {
    const live = { spanUs: HOUR_US, endUs: null };
    const back = panOverview(live, -30 * MIN_US, NOW);
    expect(back.endUs).toBe(NOW + HOUR_US * OVERVIEW_FUTURE_FRACTION - 30 * MIN_US);
    expect(panOverview(back, 10 * MIN_US, NOW).endUs).toBe(back.endUs! + 10 * MIN_US);
    expect(panOverview(back, 31 * MIN_US, NOW)).toEqual({ spanUs: HOUR_US, endUs: null });
    // Never earlier than the history kept.
    const far = panOverview(live, -60 * DAY_US, NOW);
    expect(overviewRange(far, NOW).startUs).toBe(NOW - OVERVIEW_HISTORY_US);
  });

  it('zooms keeping its end, or around a point', () => {
    const live = { spanUs: DAY_US, endUs: null };
    expect(zoomOverview(live, 2 * HOUR_US, NOW)).toEqual({ spanUs: 2 * HOUR_US, endUs: null });
    expect(zoomOverview(live, 10 * DAY_US, NOW)).toEqual({ spanUs: DAY_US, endUs: null });
    expect(zoomOverview(live, MIN_US, NOW)).toEqual({ spanUs: HOUR_US, endUs: null });
    const past = { spanUs: 4 * HOUR_US, endUs: NOW - 10 * HOUR_US };
    // Around the middle of the view: the middle stays where it was.
    const middle = past.endUs - 2 * HOUR_US;
    const zoomed = zoomOverview(past, 2 * HOUR_US, NOW, { timeUs: middle, fraction: 0.5 });
    expect(zoomed).toEqual({ spanUs: 2 * HOUR_US, endUs: middle + HOUR_US });
    // Zooming out around a point near now reaches now and follows it.
    expect(zoomOverview({ spanUs: HOUR_US, endUs: NOW - 10 * MIN_US }, 6 * HOUR_US, NOW, { timeUs: NOW - 20 * MIN_US, fraction: 0.8 }).endUs).toBeNull();
  });

  it('names its range, with now at the end while it follows now', () => {
    expect(overviewRangeLabel(overviewRange({ spanUs: DAY_US, endUs: null }, NOW), true, NOW, ZONE)).toBe('Yesterday 12:28 – now');
    expect(overviewRangeLabel({ startUs: us('2026-12-16T08:00:00Z'), endUs: us('2026-12-16T10:00:00Z') }, false, NOW, ZONE))
      .toBe('Today 08:00 – Today 10:00');
  });
});

describe('coverage requests', () => {
  it('splits the rows into groups of at most the server limit, in order', () => {
    const ids = Array.from({ length: 20 }, (_, i) => `c${i + 1}`);
    const groups = cameraGroups(ids, 16);
    expect(groups.map((group) => group.length)).toEqual([16, 4]);
    expect(groups.flat()).toEqual(ids);
    expect(cameraGroups(ids.slice(0, 16), 16)).toHaveLength(1);
    expect(cameraGroups([], 16)).toEqual([]);
    // A missing or silly limit is the documented 16.
    expect(cameraGroups(ids, 0).map((group) => group.length)).toEqual([16, 4]);
  });

  it('asks at about a pixel of time, never finer than a second', () => {
    expect(coverageResolutionUs(DAY_US, 1400)).toBe(60 * SEC_US);
    expect(coverageResolutionUs(HOUR_US, 1400)).toBe(2 * SEC_US);
    expect(coverageResolutionUs(HOUR_US, 4000)).toBe(SEC_US);
    expect(coverageResolutionUs(HOUR_US, 0)).toBe(SEC_US);
  });

  it('asks for the view and half a span either side, aligned to the resolution, ending at now', () => {
    const range = overviewRange({ spanUs: DAY_US, endUs: null }, NOW);
    const w = coverageWindowFor(range, DAY_US, 1400, NOW, 2048);
    expect(w.resolutionUs).toBe(60 * SEC_US);
    expect(w.startUs % w.resolutionUs).toBe(0);
    expect(w.endUs % w.resolutionUs).toBe(0);
    expect(w.endUs).toBeGreaterThanOrEqual(NOW);
    expect(w.endUs).toBeLessThan(NOW + w.resolutionUs);
    // Half a span before the view would be 2,160 one-minute buckets, past the server's 2,048: the margin gives way.
    expect((w.endUs - w.startUs) / w.resolutionUs).toBeLessThanOrEqual(2048);
    expect((w.endUs - w.startUs) / w.resolutionUs).toBeGreaterThan(2000);
    expect(w.startUs).toBeLessThanOrEqual(range.startUs);
    // Panned into the past, half a span either side when the server takes that many.
    const hour = overviewRange({ spanUs: HOUR_US, endUs: NOW - 5 * HOUR_US }, NOW);
    expect(coverageWindowFor(hour, HOUR_US, 1400, NOW, 4096))
      .toEqual({ startUs: hour.startUs - HOUR_US / 2, endUs: hour.endUs + HOUR_US / 2, resolutionUs: 2 * SEC_US });
    // With fewer, both margins shrink alike and the resolution stays.
    const h = coverageWindowFor(hour, HOUR_US, 1400, NOW, 2048);
    expect(h.resolutionUs).toBe(2 * SEC_US);
    expect(hour.startUs - h.startUs).toBeGreaterThan(0);
    expect(Math.abs((hour.startUs - h.startUs) - (h.endUs - hour.endUs))).toBeLessThanOrEqual(2 * SEC_US);
    expect((h.endUs - h.startUs) / h.resolutionUs).toBeLessThanOrEqual(2048);
  });

  it('coarsens the resolution when the view itself is more buckets than the server takes', () => {
    const range = overviewRange({ spanUs: DAY_US, endUs: null }, NOW);
    const w = coverageWindowFor(range, DAY_US, 1400, NOW, 1000);
    expect(w.startUs).toBeLessThanOrEqual(range.startUs);
    expect((w.endUs - w.startUs) / w.resolutionUs).toBeLessThanOrEqual(1000);
    expect(w.resolutionUs).toBeGreaterThan(60 * SEC_US);
  });

  it('keeps a window that still serves the view, and asks again when it does not', () => {
    const view = { spanUs: DAY_US, endUs: null };
    const range = overviewRange(view, NOW);
    const loaded = { ...coverageWindowFor(range, DAY_US, 1400, NOW, 2048), reachesNow: true };
    // Time moves on: the mirror grows the newest footage, nothing is asked.
    const later = overviewRange(view, NOW + 10 * MIN_US);
    expect(windowServes(loaded, later, coverageResolutionUs(DAY_US, 1400))).toBe(true);
    // A short pan back stays inside the half span asked for.
    expect(windowServes(loaded, overviewRange(panOverview(view, -6 * HOUR_US, NOW), NOW), 60 * SEC_US)).toBe(true);
    // A longer one does not.
    expect(windowServes(loaded, overviewRange(panOverview(view, -13 * HOUR_US, NOW), NOW), 60 * SEC_US)).toBe(false);
    // Zoomed in, the loaded runs are too coarse.
    expect(windowServes(loaded, overviewRange({ spanUs: HOUR_US, endUs: null }, NOW), coverageResolutionUs(HOUR_US, 1400))).toBe(false);
    // A window that ended in the past does not grow with now.
    const old = { ...loaded, reachesNow: false, endUs: NOW - HOUR_US };
    expect(windowServes(old, range, 60 * SEC_US)).toBe(false);
  });
});

describe('density strips', () => {
  it('makes each bin at least 3 px wide, from a minute up', () => {
    expect(activityResolutionUs(DAY_US, 1400)).toBe(5 * MIN_US);
    expect(activityResolutionUs(HOUR_US, 1400)).toBe(MIN_US);
    expect(activityResolutionUs(DAY_US, 300)).toBe(15 * MIN_US);
    expect(activityResolutionUs(DAY_US, 0)).toBe(60 * MIN_US);
  });

  it('colours a bin by its busiest class, a person first on a tie', () => {
    const busiest = (by: Record<string, number>) => densityBins([{ startUs: 0, endUs: MIN_US, count: 5, by_class: by, active_us: 0, motion_us: 0 }], CLASS_OF)[0].cls;
    expect(busiest({ 3: 2, 1: 1 })).toBe('animal');
    expect(busiest({ 3: 1, 1: 1 })).toBe('person');
    expect(busiest({ 2: 1, 3: 1 })).toBe('vehicle');
    expect(busiest({ 9: 4, 3: 1 })).toBe('unknown');
  });

  it('draws busier bins stronger', () => {
    expect(densityAlpha(0)).toBe(0);
    expect(densityAlpha(1)).toBeLessThan(densityAlpha(2));
    expect(densityAlpha(2)).toBeLessThan(densityAlpha(3));
    expect(densityAlpha(3)).toBe(1);
    expect(densityAlpha(40)).toBe(1);
  });

  it('keeps only bins with events, with their place in time', () => {
    const at = us('2026-12-16T10:00:00Z');
    const bucket = (i: number, count: number, by: Record<string, number>) =>
      ({ startUs: at + i * MIN_US, endUs: at + (i + 1) * MIN_US, count, by_class: by, active_us: 0, motion_us: 0 });
    expect(densityBins([bucket(0, 0, {}), bucket(1, 2, { 1: 2 }), bucket(2, 1, {})], CLASS_OF)).toEqual([
      { startUs: at + MIN_US, endUs: at + 2 * MIN_US, count: 2, cls: 'person', byClass: { person: 2 } },
      // An incident the server counted without a class still shows.
      { startUs: at + 2 * MIN_US, endUs: at + 3 * MIN_US, count: 1, cls: 'unknown', byClass: { unknown: 1 } },
    ]);
  });
});

describe('pointing at a row', () => {
  const layout = { widthPx: 1000, rowHeightPx: 18, axisPx: 18, rows: 3 };
  const range = { startUs: NOW - HOUR_US, endUs: NOW };

  it('names the row and the time under the pointer', () => {
    expect(overviewHit(500, 18 + 18 + 5, layout, range)).toEqual({ row: 1, timeUs: NOW - HOUR_US / 2 });
    expect(overviewHit(0, 18, layout, range)).toEqual({ row: 0, timeUs: NOW - HOUR_US });
    expect(overviewHit(500, 10, layout, range)).toBeNull();
    expect(overviewHit(500, 18 + 3 * 18, layout, range)).toBeNull();
    expect(overviewHit(-1, 30, layout, range)).toBeNull();
    expect(overviewHit(1001, 30, layout, range)).toBeNull();
  });

  it('seeks the painted time, clamping a drag off the track and snapping close to now', () => {
    const x = (timeUs: number) => 1000 * (timeUs - range.startUs) / HOUR_US;
    expect(overviewTimeAt(x(NOW - 30 * MIN_US), range, NOW, 1000)).toBe(NOW - 30 * MIN_US);
    expect(overviewTimeAt(x(NOW - 5 * SEC_US), range, NOW, 1000)).toBeNull();
    expect(overviewTimeAt(x(NOW - 10 * SEC_US), range, NOW, 1000)).toBe(NOW - 10 * SEC_US);
    expect(overviewTimeAt(-100, range, NOW, 1000)).toBe(range.startUs);
    expect(overviewTimeAt(1050, range, NOW, 1000)).toBeNull();
  });
});

describe('what a row shows', () => {
  const row: RowFootage = {
    main: [{ startUs: NOW - 3 * HOUR_US, endUs: NOW - 2 * HOUR_US }],
    subOnly: [{ startUs: NOW - 2 * HOUR_US, endUs: NOW - HOUR_US }],
    earliestUs: NOW - 5 * HOUR_US, loadedFromUs: NOW - 10 * HOUR_US, loadedUntilUs: Infinity, bins: null, noAccess: false,
  };
  const bin: DensityBin = { startUs: NOW - 10 * MIN_US, endUs: NOW + 5 * MIN_US, count: 1, cls: 'person', byClass: { person: 1 } };
  const there = (each: RowFootage) => rowStretches(each, { startUs: NOW - 12 * HOUR_US, endUs: NOW + HOUR_US }, NOW);
  const said = (over: Partial<RowFootage>, timeUs: number, pending?: 'loading' | 'retrying' | 'unavailable') =>
    rowCoverageAt(there({ ...row, ...over }), timeUs, NOW, pending).coverage;

  it('says what was recorded at a time', () => {
    expect(said({}, NOW - 150 * MIN_US)).toBe('recorded');
    expect(said({}, NOW - 90 * MIN_US)).toBe('sub-only');
    expect(said({}, NOW - 30 * MIN_US)).toBe('none');
    expect(said({}, NOW - 6 * HOUR_US)).toBe('before-oldest');
    expect(said({}, NOW + MIN_US)).toBe('future');
    expect(said({ loadedFromUs: NOW - 3.5 * HOUR_US }, NOW - 4 * HOUR_US)).toBe('loading');
    expect(said({ loadedFromUs: null, loadedUntilUs: null }, NOW - 4 * HOUR_US)).toBe('loading');
    // A first load that failed reads as such, never as loading.
    expect(said({ loadedFromUs: null, loadedUntilUs: null }, NOW - 4 * HOUR_US, 'retrying')).toBe('retrying');
    expect(said({}, NOW - 150 * MIN_US, 'retrying')).toBe('recorded');
  });

  it('says nothing the track does not draw: past the hours loaded, on a refused row, or later than now', () => {
    // Panned right of the hours loaded, with the newest footage already known from the mirror: hatched, so loading.
    const behind = { main: [{ startUs: NOW - 3 * HOUR_US, endUs: NOW }], loadedUntilUs: NOW - 2.5 * HOUR_US };
    expect(said(behind, NOW - 2.75 * HOUR_US)).toBe('recorded');
    expect(said(behind, NOW - HOUR_US)).toBe('loading');
    // A row the server refused, or one without access, is an empty well: no footage and no events in its card.
    const closed = there({ ...row, bins: [bin], noAccess: true });
    expect(rowCoverageAt(closed, NOW - 150 * MIN_US, NOW, 'unavailable')).toEqual({ coverage: 'unavailable', bin: null });
    expect(rowCoverageAt(closed, NOW - 5 * MIN_US, NOW)).toEqual({ coverage: 'no-access', bin: null });
    // The bin now is in ends, drawn and counted, at now.
    expect(rowCoverageAt(there({ ...row, bins: [bin] }), NOW - MIN_US, NOW).bin).toEqual({ ...bin, endUs: NOW });
    expect(rowCoverageAt(there({ ...row, bins: [bin] }), NOW + MIN_US, NOW)).toEqual({ coverage: 'future', bin: null });
  });

  it('uses the Mac’s words', () => {
    const note = (coverage: RowCoverage) => overviewCard({ name: 'Barn', timeUs: NOW - HOUR_US, nowUs: NOW, timeZone: ZONE, density: true, bin: null, coverage }).note;
    expect(Object.fromEntries((['recorded', 'sub-only', 'none', 'before-oldest', 'future', 'loading', 'retrying', 'unavailable', 'no-access'] as const).map((each) => [each, note(each)]))).toEqual({
      recorded: 'Recorded', 'sub-only': 'Recorded at low quality', none: 'No recording', 'before-oldest': 'Before the oldest recording',
      future: 'Later than now', loading: 'Loading…', retrying: 'Couldn’t load', unavailable: 'Couldn’t load', 'no-access': 'Playback unavailable',
    });
  });

  it('gives the time pointed at after now, not now’s', () => {
    const late = us('2026-12-16T23:55:00Z');
    const card = (timeUs: number, nowUs: number) => overviewCard({ name: 'Barn', timeUs, nowUs, timeZone: ZONE, density: true, bin: null, coverage: 'future' }).time;
    expect(card(NOW + 15 * MIN_US, NOW)).toBe('12:15');
    expect(card(late + 20 * MIN_US, late)).toMatch(/^00:15 · /);
  });

  it('draws an offline tail from the last footage only while the camera is offline and not recording', () => {
    const stopped = { main: { earliest_us: 0, last_end_us: NOW - HOUR_US, rewrites: 0 }, sub: { earliest_us: 0, last_end_us: NOW - 2 * HOUR_US, rewrites: 0 } };
    expect(offlineTailFrom(stopped, true)).toBe(NOW - HOUR_US);
    expect(offlineTailFrom(stopped, false)).toBeNull();
    expect(offlineTailFrom({ main: { earliest_us: 0, recording_since_us: NOW - MIN_US, rewrites: 0 } }, true)).toBeNull();
    expect(offlineTailFrom(null, true)).toBeNull();
  });

  it('fills the hover card from the bin under the pointer', () => {
    const bin = { startUs: us('2026-12-16T00:24:00Z'), endUs: us('2026-12-16T00:29:00Z'), count: 2, cls: 'animal' as const, byClass: { animal: 2 } };
    expect(overviewCard({ name: 'Barn', timeUs: bin.startUs + MIN_US, nowUs: NOW, timeZone: ZONE, density: true, bin, coverage: 'recorded' }))
      .toEqual({ title: 'Barn', time: '00:24–00:29', parts: [{ cls: 'animal', text: '2 animals' }], note: null });
    expect(overviewCard({ name: 'Barn', timeUs: us('2026-12-15T23:00:00Z'), nowUs: NOW, timeZone: ZONE, density: true, bin: null, coverage: 'none' }))
      .toEqual({ title: 'Barn', time: '23:00 · Yesterday', parts: [], note: 'No recording' });
    const mixed = { ...bin, count: 3, cls: 'person' as const, byClass: { person: 1, vehicle: 2 } };
    expect(overviewCard({ name: 'Drive', timeUs: bin.startUs, nowUs: NOW, timeZone: ZONE, density: true, bin: mixed, coverage: 'recorded' }).parts)
      .toEqual([{ cls: 'person', text: '1 person' }, { cls: 'vehicle', text: '2 vehicles' }]);
    const kinds = { ...mixed, byType: { 201: 1, 101: 1 } };
    expect(overviewCard({ name: 'Drive', timeUs: bin.startUs, nowUs: NOW, timeZone: ZONE, density: true, bin: kinds, vehicleTypes: (byType) => `${Object.keys(byType ?? {}).length} kinds`, coverage: 'recorded' }).parts)
      .toEqual([{ cls: 'person', text: '1 person' }, { cls: 'vehicle', text: '2 vehicles: 2 kinds' }]);
    // A Disabled camera's row says so and offers nothing to open.
    expect(overviewCard({ name: 'Shed', timeUs: bin.startUs, nowUs: NOW, timeZone: ZONE, density: true, bin, coverage: 'recorded', disabled: true }))
      .toMatchObject({ title: 'Shed is disabled' });
    // No counts at all, the time under the pointer.
    expect(overviewCard({ name: 'Barn', timeUs: us('2026-12-16T11:59:30Z'), nowUs: NOW, timeZone: ZONE, density: false, bin: null, coverage: 'sub-only' }))
      .toEqual({ title: 'Barn', time: '11:59', parts: [], note: 'Recorded at low quality' });
    expect(overviewCard({ name: 'Barn', timeUs: NOW - HOUR_US, nowUs: NOW, timeZone: ZONE, density: false, bin: null, coverage: 'no-access' }))
      .toEqual({ title: 'Barn', time: '11:00', parts: [], note: 'Playback unavailable' });
  });

  describe('placing the hover card', () => {
    // Four 22 px rows under a 32 px header and an 18 px axis, 12 px below the last: a sheet 150 px high.
    const sheet = { headBottom: 32, width: 180, height: 48, boundsWidth: 1400, boundsHeight: 150 };
    const row = (i: number) => ({ rowTop: 50 + i * 22, rowBottom: 72 + i * 22 });

    it('goes 10 px right of the pointer, below the first two rows and just above the others', () => {
      expect(placeOverviewCard({ ...sheet, ...row(0), x: 700 })).toEqual({ left: 710, top: 74 });
      expect(placeOverviewCard({ ...sheet, ...row(1), x: 700 })).toEqual({ left: 710, top: 96 });
      expect(placeOverviewCard({ ...sheet, ...row(2), x: 700 })).toEqual({ left: 710, top: 44 });
      expect(placeOverviewCard({ ...sheet, ...row(3), x: 700 })).toEqual({ left: 710, top: 66 });
    });

    it('goes to the pointer’s left where the right has no room, and stays inside the sheet', () => {
      expect(placeOverviewCard({ ...sheet, ...row(2), x: 1300 }).left).toBe(1300 - 10 - 180);
      expect(placeOverviewCard({ ...sheet, ...row(2), x: 150, boundsWidth: 300 }).left).toBe(4);
    });

    it('never covers the header, with one camera or with the rows scrolled', () => {
      expect(placeOverviewCard({ ...sheet, ...row(0), x: 700, boundsHeight: 84 }).top).toBe(32);
      for (let scrolled = 0; scrolled < 200; scrolled++) {
        for (let i = 0; i < 12; i++) {
          const place = placeOverviewCard({ ...sheet, x: 700, rowTop: row(i).rowTop - scrolled, rowBottom: row(i).rowBottom - scrolled });
          expect(place.top).toBeGreaterThanOrEqual(32);
          expect(place.top + 48).toBeLessThanOrEqual(150);
        }
      }
    });
  });

  it('goes above a sheet with no room under its header', () => {
    expect(placeOverviewCard({ x: 700, rowTop: 50, rowBottom: 72, headBottom: 40, width: 180, height: 65, boundsWidth: 1400, boundsHeight: 90 }).top).toBe(-67);
  });

  it('names the day of the selected time, of now while following it, else of the middle of the view', () => {
    const range = { startUs: NOW - 20 * HOUR_US, endUs: NOW + HOUR_US };
    expect(overviewDayUs(range, true, null, NOW)).toBe(NOW);
    expect(overviewDayUs(range, true, NOW - 15 * HOUR_US, NOW)).toBe(NOW - 15 * HOUR_US);
    const back = { startUs: NOW - 80 * HOUR_US, endUs: NOW - 60 * HOUR_US };
    // Back at now with the grid at a time out of view: today, though most of the view is yesterday.
    expect(overviewDayUs(range, true, NOW - 90 * HOUR_US, NOW)).toBe(NOW);
    expect(overviewDayUs(back, false, null, NOW)).toBe(NOW - 70 * HOUR_US);
    expect(overviewDayUs(back, false, NOW - 5 * HOUR_US, NOW)).toBe(NOW - 70 * HOUR_US);
  });
});
