// The camera timeline zooms to an event while it plays, keeps the scale a person set for afterwards, and glides instead
// of jumping: the cases of the Mac app's `TimelineScaleTests.swift`, and the web's own (a gesture taken away, a row
// known late, play running out of footage).
import { describe, expect, it } from 'vitest';
import type { PickedEvent } from '../src/ui/camera-dock';
import { CameraScale } from '../src/ui/camera-scale';
import { Glide, GLIDE_MS, type Place } from '../src/ui/timeline/glide';
import { OwnSpan, OWN_SPAN_KEY } from '../src/ui/timeline/own-span';
import { DAY_US, HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView, FIXED_PLAYHEAD_FRACTION, zoomViewAroundPlayhead } from '../src/ui/timeline/view';
import { DEFAULT_SPAN_US, zoomOutSpanUs } from '../src/ui/timeline/zoom';

const NOW = Date.UTC(2026, 11, 14, 15, 30) * 1_000;
const OWN = 2 * HOUR_US;
const CLUSTER = 5 * MIN_US;
const FITTED = 20 * MIN_US;

function storage(first: Record<string, string> = {}) {
  const kept = new Map(Object.entries(first));
  return { kept, getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => { kept.set(key, value); } };
}

/** A recorded camera whose person has chosen two hours. */
function recorded({ still = false, own = OWN, kept = storage({ [OWN_SPAN_KEY]: String(own) }) } = {}) {
  let ms = 1_000;
  let due: (() => void) | null = null;
  const motion = { still };
  const scale = new CameraScale({
    nowUs: NOW, own: new OwnSpan(() => kept), still: () => motion.still, changed: () => {},
    clock: { now: () => ms, frame: (run) => { due = run; return () => { if (due === run) due = null; }; } },
  });
  scale.width(1_000);
  const pass = (by: number) => {
    for (const end = ms + by; ms < end;) {
      ms = Math.min(end, ms + 10);
      const run = due;
      due = null;
      run?.();
    }
  };
  const at = NOW - 10 * HOUR_US;
  scale.moveTo(at);
  return { scale, kept, motion, pass, at, arrive: () => pass(GLIDE_MS), moving: () => due !== null };
}

/** Four minutes long unless it says otherwise, which fits on the track at twenty. */
/** Where a time is on the track, from 0 to 1. */
const positionAt = (at: Place, timeUs: number) => FIXED_PLAYHEAD_FRACTION + (timeUs - at.playheadUs) / at.spanUs;
const event = (startUs: number, seconds = 240): PickedEvent => ({ startUs, endUs: startUs + seconds * SEC_US });
const place = (scale: CameraScale) => ({ playheadUs: scale.drawn.playheadUs, spanUs: scale.drawn.spanUs });
const clusterAt = (playheadUs: number, spanUs = CLUSTER) => createTimelineView({ model: 'fixed', playheadUs, spanUs, widthPx: 1_000 });
const kept = (box: { kept: ReturnType<typeof storage> }) => Number(box.kept.getItem(OWN_SPAN_KEY));

describe('the person’s own scale', () => {
  it('is an hour the first time, then what they set, in every camera that opens', () => {
    const box = storage();
    const first = recorded({ kept: box });
    expect(first.scale.drawn.spanUs).toBe(DEFAULT_SPAN_US);
    first.scale.zoom(OWN, NOW);
    expect(recorded({ kept: box }).scale.drawn.spanUs).toBe(OWN);
    expect(first.scale.visiting).toBe(false);
  });

  it('is within the zoom’s limits, and an hour for anything that is no span', () => {
    for (const [stored, spanUs] of [['60000000', 5 * MIN_US], [String(9 * DAY_US), DAY_US], ['', DEFAULT_SPAN_US], ['later', DEFAULT_SPAN_US], ['-5', DEFAULT_SPAN_US], ['null', DEFAULT_SPAN_US]] as const) {
      expect(new OwnSpan(() => storage({ [OWN_SPAN_KEY]: stored })).read(), stored).toBe(spanUs);
    }
  });

  it('is kept for the visit to the page where the browser keeps nothing', () => {
    const own = new OwnSpan(() => { throw new Error('denied'); });
    expect(own.read()).toBe(DEFAULT_SPAN_US);
    own.write(OWN);
    expect(own.read()).toBe(OWN);
  });

  it('is the only one that is kept: never a visit’s', () => {
    const box = recorded();
    box.scale.openCluster(clusterAt(box.at));
    box.scale.open('a', event(box.at), NOW, null);
    box.arrive();
    expect(kept(box)).toBe(OWN);
  });
});

describe('an event is a visit', () => {
  it('fits from where the track was, and the next one takes over', () => {
    const { scale, at, arrive } = recorded();
    const before = place(scale);
    for (const [away, seconds, spanUs] of [[-20, 240, FITTED], [400, 10, CLUSTER], [-200, 2_400, 200 * MIN_US]]) {
      const incident = event(at + away * MIN_US, seconds);
      scale.open(String(away), incident, NOW, null);
      if (away === -20) expect(place(scale)).toEqual(before);
      arrive();
      expect(place(scale)).toEqual({ playheadUs: incident.startUs, spanUs });
      expect(positionAt(place(scale), incident.endUs!)).toBeLessThanOrEqual(0.95);
      expect([scale.visiting, scale.ownSpanUs]).toEqual([true, OWN]);
    }
  });

  it('goes back when the playhead leaves it, and not while it moves within it', () => {
    const { scale, at } = recorded({ still: true });
    const open = () => {
      scale.open('a', event(at), NOW, null);
      expect(scale.drawn.spanUs).toBe(FITTED);
    };
    open();
    scale.moveTo(at + 3 * MIN_US);
    expect(scale.drawn.spanUs).toBe(FITTED);
    // It can open on a picture just before its start.
    scale.moveTo(at - SEC_US);
    expect(scale.drawn.spanUs).toBe(FITTED);
    scale.moveTo(at + 4 * MIN_US);
    expect(place(scale)).toEqual({ playheadUs: at + 4 * MIN_US, spanUs: OWN });
    open();
    scale.moveTo(at - MIN_US);
    expect(scale.drawn.spanUs).toBe(OWN);
  });

  it('stays while a hand drags within it, and goes back when it is let go off it', () => {
    for (const [away, spanUs] of [[2, FITTED], [30, OWN]]) {
      const { scale, at, arrive } = recorded();
      scale.open('a', event(at), NOW, null);
      arrive();
      const target = at + away * MIN_US;
      scale.grab();
      scale.hand({ ...scale.drawn, playheadUs: target });
      expect(place(scale)).toEqual({ playheadUs: target, spanUs: FITTED });
      expect(scale.release({ kind: 'commit', timeUs: target }, NOW, false)).toBe(false);
      expect(scale.drawn.spanUs, 'the scale waits for the hand').toBe(FITTED);
      scale.letGo();
      arrive();
      expect(place(scale)).toEqual({ playheadUs: target, spanUs });
      expect(scale.visiting).toBe(spanUs === FITTED);
    }
  });

  it('goes back once at its end, eased, and a scale set after that stands', () => {
    const { scale, at, arrive } = recorded();
    scale.open('a', event(at), NOW, null);
    arrive();
    scale.moveTo(at + 239 * SEC_US);
    expect(scale.visiting).toBe(true);
    scale.moveTo(at + 240 * SEC_US);
    expect(scale.visiting).toBe(false);
    expect(scale.drawn.spanUs).toBe(FITTED);
    arrive();
    expect(scale.drawn.spanUs).toBe(OWN);
    scale.zoom(CLUSTER * 2, NOW);
    scale.moveTo(at + 250 * SEC_US);
    expect(scale.drawn.spanUs).toBe(CLUSTER * 2);
  });

  it('goes back when play runs out of footage at its end, and not in a break in the middle of it', () => {
    const { scale, at } = recorded({ still: true });
    scale.open('a', event(at), NOW, null);
    scale.ranOut(at + MIN_US);
    expect(scale.visiting).toBe(true);
    scale.ranOut(at + 4 * MIN_US);
    expect(scale.visiting).toBe(false);
    scale.open('a', event(at), NOW, null);
    scale.ranOut(null);
    expect(scale.visiting).toBe(false);
    scale.openCluster(clusterAt(at));
    scale.ranOut(null);
    expect(scale.visiting, 'a cluster lasts until it is left').toBe(true);
  });

  it('goes back at once by the label, and playing on does not zoom again', () => {
    const { scale, at } = recorded({ still: true });
    scale.open('a', event(at), NOW, null);
    expect(scale.inCluster).toBe(false);
    scale.endVisit();
    expect(place(scale)).toEqual({ playheadUs: at, spanUs: OWN });
    scale.moveTo(at + MIN_US);
    scale.bounds('a', { startUs: at, endUs: at + 30 * MIN_US }, NOW);
    expect(scale.drawn.spanUs).toBe(OWN);
  });

  it('that was still going on when it opened goes back once it has ended', () => {
    const { scale } = recorded({ still: true });
    const at = NOW - 6 * MIN_US;
    scale.open('a', { startUs: at, endUs: null, active: true }, NOW, null);
    expect(scale.drawn.spanUs).toBe(30 * MIN_US);
    scale.moveTo(at + MIN_US);
    scale.bounds('a', { startUs: at, endUs: at + 90 * SEC_US }, NOW);
    expect(scale.visiting).toBe(true);
    scale.moveTo(at + 91 * SEC_US);
    expect(scale.visiting).toBe(false);
    // Paused past the end already when the end comes.
    scale.open('b', { startUs: at, endUs: null, active: true }, NOW, null);
    scale.moveTo(at + 2 * MIN_US);
    scale.bounds('b', { startUs: at, endUs: at + MIN_US }, NOW);
    expect(scale.visiting).toBe(false);
  });

  it('widens to its row once that is known, and never narrows', () => {
    const { scale, at } = recorded({ still: true });
    scale.open('b', event(at, 8), NOW, null);
    expect(scale.drawn.spanUs).toBe(CLUSTER);
    scale.bounds('other', { startUs: at - HOUR_US, endUs: at }, NOW);
    expect(scale.drawn.spanUs).toBe(CLUSTER);
    scale.bounds('b', { startUs: at - 9 * SEC_US, endUs: at + 113 * SEC_US }, NOW);
    expect(place(scale)).toEqual({ playheadUs: at, spanUs: 565 * SEC_US });
    scale.bounds('b', { startUs: at, endUs: at + 8 * SEC_US }, NOW);
    expect(scale.drawn.spanUs).toBe(565 * SEC_US);
    // The other clips of the row are part of the visit.
    scale.bounds('b', { startUs: at - 9 * SEC_US, endUs: at + 113 * SEC_US }, NOW);
    scale.moveTo(at + 100 * SEC_US);
    expect(scale.visiting).toBe(true);
  });

  it('of no length is not over as it opens', () => {
    const { scale, at } = recorded({ still: true });
    scale.open('a', event(at, 0), NOW, null);
    scale.moveTo(at);
    expect(scale.visiting).toBe(true);
    scale.moveTo(at + SEC_US);
    expect(scale.visiting).toBe(false);
  });

  it('opens at the oldest footage when it began before it', () => {
    const { scale, at } = recorded({ still: true });
    scale.open('a', event(at), NOW, at + MIN_US);
    expect(scale.drawn.playheadUs).toBe(at + MIN_US);
    expect(scale.visiting).toBe(true);
  });
});

describe('a cluster is a visit', () => {
  it('eases in and back, with the playhead on its first event', () => {
    const { scale, at, arrive } = recorded();
    const before = place(scale), start = at - 40 * MIN_US;
    scale.openCluster(clusterAt(start));
    expect(place(scale)).toEqual(before);
    expect(scale.inCluster).toBe(true);
    arrive();
    expect(place(scale)).toEqual({ playheadUs: start, spanUs: CLUSTER });
    scale.endVisit();
    expect(place(scale)).toEqual({ playheadUs: start, spanUs: CLUSTER });
    arrive();
    expect(place(scale)).toEqual({ playheadUs: start, spanUs: OWN });
    expect(scale.inCluster).toBe(false);
  });

  it('inside another still returns to the person’s own scale, and an event in it fits and then goes there', () => {
    const { scale, at } = recorded({ still: true });
    scale.openCluster(clusterAt(at, CLUSTER * 4));
    scale.openCluster(clusterAt(at));
    scale.open('a', event(at + MIN_US), NOW, null);
    expect([scale.inCluster, scale.drawn.spanUs]).toEqual([false, FITTED]);
    scale.moveTo(at + 6 * MIN_US);
    expect(scale.drawn.spanUs).toBe(OWN);
  });

  it('is left by a click beside the events, which moves there in the same ease', () => {
    const { scale, at, arrive } = recorded();
    scale.openCluster(clusterAt(at));
    arrive();
    const before = place(scale), target = at - MIN_US;
    scale.grab();
    scale.hand({ ...scale.drawn, playheadUs: target });
    scale.release({ kind: 'commit', timeUs: target }, NOW, true);
    scale.letGo();
    expect(place(scale)).toEqual(before);
    expect([scale.timeline.view.playheadUs, scale.timeline.view.spanUs]).toEqual([target, OWN]);
    arrive();
    expect(place(scale)).toEqual({ playheadUs: target, spanUs: OWN });
  });

  it('is kept by a drag, and by playing past its last event', () => {
    const { scale, at } = recorded({ still: true });
    scale.openCluster(clusterAt(at));
    scale.grab();
    scale.hand({ ...scale.drawn, playheadUs: at + HOUR_US });
    scale.release({ kind: 'commit', timeUs: at + HOUR_US }, NOW, false);
    scale.letGo();
    scale.moveTo(at + 2 * HOUR_US);
    expect([scale.inCluster, scale.drawn.spanUs]).toEqual([true, CLUSTER]);
  });
});

describe('zooming by hand and going live', () => {
  const visits: [string, (scale: CameraScale, at: number) => void][] = [
    ['a cluster', (scale, at) => scale.openCluster(clusterAt(at))],
    ['an event', (scale, at) => scale.open('a', event(at), NOW, null)],
  ];

  it.each(visits)('a zoom by hand during %s makes the scale theirs: nothing moves by itself, and nothing goes back', (_, visit) => {
    for (const zoom of [
      (scale: CameraScale) => scale.zoom(zoomOutSpanUs(scale.drawn.spanUs), NOW),
      (scale: CameraScale) => scale.hand(zoomViewAroundPlayhead(scale.drawn, zoomOutSpanUs(scale.drawn.spanUs))),
    ]) {
      const box = recorded();
      const { scale, at, arrive } = box;
      visit(scale, at);
      arrive();
      const spanUs = zoomOutSpanUs(scale.drawn.spanUs);
      zoom(scale);
      expect([scale.visiting, scale.drawn.spanUs, kept(box), box.moving()]).toEqual([false, spanUs, spanUs, false]);
      scale.moveTo(at + 5 * HOUR_US);
      expect(scale.drawn.spanUs).toBe(spanUs);
    }
  });

  it.each(visits)('going live leaves %s', (_, visit) => {
    const { scale, at, arrive } = recorded();
    visit(scale, at);
    arrive();
    const spanUs = scale.drawn.spanUs;
    scale.goLive(NOW);
    expect([scale.visiting, scale.timeline.live, scale.drawn.spanUs]).toEqual([false, true, spanUs]);
    arrive();
    expect(place(scale)).toEqual({ playheadUs: NOW, spanUs: OWN });
  });

  it('a release at the live edge goes live, by the scale on the screen', () => {
    const { scale, at, arrive } = recorded();
    scale.openCluster(clusterAt(at));
    arrive();
    scale.grab();
    scale.hand({ ...scale.drawn, playheadUs: NOW - SEC_US });
    expect(scale.release({ kind: 'commit', timeUs: NOW - SEC_US }, NOW, false)).toBe(true);
    scale.letGo();
    arrive();
    expect([scale.visiting, scale.timeline.live, scale.drawn.spanUs]).toEqual([false, true, OWN]);
  });

  it('a pinch while live leaves the gesture the view it made', () => {
    const { scale } = recorded();
    scale.goLive(NOW);
    scale.grab();
    const pinched = zoomViewAroundPlayhead(scale.drawn, HOUR_US);
    scale.hand(pinched);
    expect(scale.drawn).toEqual(pinched);
    expect(scale.timeline.live).toBe(true);
  });

  it('a pinch that is taken away gives back the visit and the scale it began with', () => {
    const box = recorded();
    const { scale, at, arrive } = box;
    scale.openCluster(clusterAt(at));
    arrive();
    scale.grab();
    const before = scale.drawn;
    scale.hand(zoomViewAroundPlayhead(before, HOUR_US));
    expect(scale.visiting).toBe(false);
    // What another tab set meanwhile stays.
    box.kept.setItem(OWN_SPAN_KEY, String(FITTED));
    scale.hand(before);
    scale.cancel();
    scale.letGo();
    arrive();
    expect([scale.inCluster, scale.ownSpanUs, kept(box), scale.drawn.spanUs]).toEqual([true, OWN, FITTED, CLUSTER]);
  });

  it('a pinch is written once, when it ends, and one that comes back to where it began is a zoom like any other', () => {
    const box = recorded();
    const { scale, at, arrive } = box;
    scale.openCluster(clusterAt(at));
    arrive();
    scale.grab();
    const before = scale.drawn;
    scale.hand(zoomViewAroundPlayhead(before, 2 * CLUSTER));
    expect(kept(box)).toBe(OWN);
    scale.hand(before);
    scale.letGo();
    arrive();
    expect([scale.visiting, scale.ownSpanUs, kept(box), scale.drawn.spanUs]).toEqual([false, CLUSTER, CLUSTER, CLUSTER]);
  });
});

describe('the movement', () => {
  it('a hand takes over what is on the screen, and the scale goes on once it lets go', () => {
    const { scale, at, pass, arrive, moving } = recorded();
    scale.openCluster(clusterAt(at - 40 * MIN_US));
    pass(60);
    const shown = place(scale);
    expect(shown.spanUs).toBeLessThan(OWN);
    expect(shown.spanUs).toBeGreaterThan(CLUSTER);
    scale.grab();
    pass(400);
    expect([place(scale), moving()]).toEqual([shown, false]);
    scale.hand({ ...scale.drawn, playheadUs: shown.playheadUs - MIN_US });
    expect(place(scale)).toEqual({ playheadUs: shown.playheadUs - MIN_US, spanUs: shown.spanUs });
    scale.release({ kind: 'commit', timeUs: shown.playheadUs - MIN_US }, NOW, false);
    scale.letGo();
    expect(scale.drawn.spanUs).toBe(shown.spanUs);
    arrive();
    expect(place(scale)).toEqual({ playheadUs: shown.playheadUs - MIN_US, spanUs: CLUSTER });
    expect(scale.inCluster).toBe(true);
  });

  it('goes on from there after a drag that is taken away, at the width the track has now', () => {
    const { scale, at, pass, arrive } = recorded();
    const start = at - 40 * MIN_US;
    scale.openCluster(clusterAt(start));
    pass(60);
    const shown = place(scale);
    scale.grab();
    scale.hand({ ...scale.drawn, playheadUs: shown.playheadUs - MIN_US });
    scale.width(700);
    scale.hand({ ...scale.drawn, playheadUs: shown.playheadUs });
    scale.cancel();
    expect(place(scale)).toEqual(shown);
    scale.letGo();
    arrive();
    expect(place(scale)).toEqual({ playheadUs: start, spanUs: CLUSTER });
    expect([scale.drawn.widthPx, scale.inCluster]).toEqual([700, true]);
  });

  it('taken away, a gesture undoes only what the hand did', () => {
    const box = recorded({ still: true });
    const { scale, at } = box;
    scale.openCluster(clusterAt(at));
    scale.grab();
    scale.open('a', event(at - HOUR_US), NOW, null);
    scale.cancel();
    scale.letGo();
    expect([scale.at?.kind, scale.drawn.playheadUs]).toEqual(['event', at - HOUR_US]);
    // A glide the press stopped was committed: the pinch after it is taken away, and not the commit.
    scale.grab();
    scale.hand({ ...scale.drawn, playheadUs: at + HOUR_US });
    scale.release({ kind: 'commit', timeUs: at + HOUR_US }, NOW, false);
    scale.hand(zoomViewAroundPlayhead(scale.drawn, HOUR_US));
    scale.cancel();
    scale.letGo();
    expect(place(scale)).toEqual({ playheadUs: at + HOUR_US, spanUs: OWN });
    expect(kept(box)).toBe(OWN);
  });

  it('waits for the hand when the event ends under it', () => {
    for (const still of [false, true]) {
      const { scale, at, arrive, motion } = recorded({ still: true });
      scale.open('a', event(at), NOW, null);
      motion.still = still;
      scale.grab();
      scale.hand({ ...scale.drawn, playheadUs: at + MIN_US });
      scale.endVisit();
      expect(scale.visiting).toBe(false);
      expect(place(scale)).toEqual({ playheadUs: at + MIN_US, spanUs: FITTED });
      scale.letGo();
      expect(scale.drawn.spanUs).toBe(still ? OWN : FITTED);
      arrive();
      expect(place(scale)).toEqual({ playheadUs: at + MIN_US, spanUs: OWN });
    }
  });

  it('a zoom during it is at once, and only the place still moves', () => {
    const { scale, at, pass, arrive } = recorded();
    const start = at - 40 * MIN_US;
    scale.openCluster(clusterAt(start));
    pass(40);
    for (const spanUs of [CLUSTER * 3, CLUSTER * 4]) {
      const { playheadUs } = scale.drawn;
      scale.zoom(spanUs, NOW);
      expect(place(scale)).toEqual({ playheadUs, spanUs });
    }
    arrive();
    expect(place(scale)).toEqual({ playheadUs: start, spanUs: CLUSTER * 4 });
  });

  it('playing on during it moves the place it goes to', () => {
    const { scale, at, pass, arrive } = recorded();
    scale.open('a', event(at - HOUR_US), NOW, null);
    pass(100);
    scale.moveTo(at - HOUR_US + SEC_US);
    arrive();
    expect(place(scale)).toEqual({ playheadUs: at - HOUR_US + SEC_US, spanUs: FITTED });
  });

  it('is none with reduced motion', () => {
    const { scale, at, moving } = recorded({ still: true });
    scale.openCluster(clusterAt(at - HOUR_US));
    expect([place(scale), moving()]).toEqual([{ playheadUs: at - HOUR_US, spanUs: CLUSTER }, false]);
    scale.endVisit();
    expect([place(scale), moving()]).toEqual([{ playheadUs: at - HOUR_US, spanUs: OWN }, false]);
  });

  it('starts and ends exactly, and what it goes to moves straight to the playhead', () => {
    const wide = { playheadUs: 1_797_763_200_000_123, spanUs: DAY_US };
    const close = { playheadUs: wide.playheadUs - 400 * MIN_US, spanUs: CLUSTER };
    for (const [from, to] of [[wide, close], [close, wide]]) {
      const glide = new Glide(from, to);
      expect([to.playheadUs + glide.offsetAt(0), glide.spanAt(0)]).toEqual([from.playheadUs, from.spanUs]);
      expect([glide.offsetAt(GLIDE_MS), glide.spanAt(GLIDE_MS)]).toEqual([0, to.spanUs]);
    }
    const glide = new Glide(wide, close);
    const places = Array.from({ length: 31 }, (_, i) => positionAt({ playheadUs: close.playheadUs + glide.offsetAt(i * 10), spanUs: glide.spanAt(i * 10) }, close.playheadUs));
    expect(places).toEqual([...places].sort((a, b) => a - b));
    expect(places.at(-1)).toBe(0.75);
    // A long way starts one track away.
    expect(new Glide({ playheadUs: 0, spanUs: OWN }, { playheadUs: 50 * DAY_US, spanUs: OWN }).offsetAt(0)).toBe(-OWN);
  });
});
