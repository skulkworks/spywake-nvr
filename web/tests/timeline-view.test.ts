import { describe, expect, it } from 'vitest';
import { buildTrackItems, viewForClusterTap, type ClusterPill } from '../src/ui/timeline/events';
import { flingFromPointerVelocity, flingPositionAt } from '../src/ui/timeline/fling';
import { jumpByDay, jumpByOffset } from '../src/ui/timeline/jumps';
import { snapDragTime } from '../src/ui/timeline/snap';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { zoomSpanByPinch, zoomSpanByWheel } from '../src/ui/timeline/zoom';
import {
  FIXED_PLAYHEAD_FRACTION,
  MOVING_EDGE_PAN_MARGIN_PX,
  WIDE_LAYOUT_MIN_WIDTH_PX,
  createTimelineView,
  dragFixedPlayheadUs,
  edgePanFactor,
  panMovingView,
  panMovingViewByPx,
  playheadX,
  timeToX,
  timelineLayout,
  xToTime,
  zoomViewAroundPlayhead,
  zoomViewAroundX,
} from '../src/ui/timeline/view';

const BASE = Date.parse('2026-12-13T18:00:00Z') * 1_000;

describe('timeline view', () => {
  it('places the fixed playhead three quarters along the track', () => {
    expect(FIXED_PLAYHEAD_FRACTION).toBe(0.75);
    const view = createTimelineView({
      playheadUs: BASE,
      spanUs: HOUR_US,
      widthPx: 800,
    });
    expect(view.model).toBe('fixed');
    expect(view.startUs).toBe(BASE - 45 * MIN_US);
    expect(view.endUs).toBe(BASE + 15 * MIN_US);
    expect(playheadX(view)).toBe(600);
    expect(timeToX(view, view.startUs)).toBe(0);
    expect(timeToX(view, view.endUs)).toBe(800);
  });

  const roundTripCases: Array<{
    name: string;
    model: 'fixed' | 'moving';
    spanUs: number;
    widthPx: number;
    xs: number[];
  }> = [
    { name: 'fixed 1h @ 1000px', model: 'fixed', spanUs: HOUR_US, widthPx: 1000, xs: [0, 125, 500, 750, 1000] },
    { name: 'fixed 5m @ 360px', model: 'fixed', spanUs: 5 * MIN_US, widthPx: 360, xs: [0, 90, 270, 360] },
    { name: 'moving 24h @ 960px', model: 'moving', spanUs: 24 * HOUR_US, widthPx: 960, xs: [0, 36, 480, 924, 960] },
    { name: 'moving 1h @ 600px', model: 'moving', spanUs: HOUR_US, widthPx: 600, xs: [0, 150, 300, 576, 600] },
  ];

  it.each(roundTripCases)('round-trips x <-> time accurately ($name)', ({ model, spanUs, widthPx, xs }) => {
    const view = createTimelineView({
      model,
      playheadUs: BASE,
      spanUs,
      widthPx,
      viewEndUs: model === 'moving' ? BASE + spanUs * 0.1 : undefined,
    });
    for (const x of xs) {
      const t = xToTime(view, x);
      expect(timeToX(view, t)).toBeCloseTo(x, 8);
    }
  });

  it('zooms around the playhead in fixed model without moving the playhead time or x', () => {
    const view = createTimelineView({
      model: 'fixed',
      playheadUs: BASE,
      spanUs: HOUR_US,
      widthPx: 800,
    });
    const zoomedOut = zoomViewAroundPlayhead(view, 4 * HOUR_US);
    expect(zoomedOut.playheadUs).toBe(BASE);
    expect(playheadX(zoomedOut)).toBe(600);
    expect(zoomedOut.startUs).toBe(BASE - 3 * HOUR_US);
    expect(zoomedOut.endUs).toBe(BASE + 1 * HOUR_US);
  });

  it('keeps the playhead fixed when zooming around x in the fixed model, and pins anchorX in the moving model', () => {
    const fixed = createTimelineView({
      model: 'fixed',
      playheadUs: BASE,
      spanUs: HOUR_US,
      widthPx: 800,
    });
    const anchorX = 200; // 25% from left

    // Fixed model: zoomViewAroundX matches zoomViewAroundPlayhead and never changes playheadUs
    const fixedZoomed = zoomViewAroundX(fixed, 2 * HOUR_US, anchorX);
    const fixedAroundPlayhead = zoomViewAroundPlayhead(fixed, 2 * HOUR_US);
    expect(fixedZoomed).toEqual(fixedAroundPlayhead);
    expect(fixedZoomed.playheadUs).toBe(BASE);
    expect(playheadX(fixedZoomed)).toBe(600);

    // Moving model: time under anchorX stays fixed at anchorX
    const moving = createTimelineView({
      model: 'moving',
      playheadUs: BASE,
      spanUs: HOUR_US,
      widthPx: 800,
      viewEndUs: BASE + 15 * MIN_US,
    });
    const anchorTime = xToTime(moving, anchorX);
    expect(anchorTime).toBe(BASE - 30 * MIN_US);
    const movingZoomed = zoomViewAroundX(moving, 30 * MIN_US, anchorX);
    expect(xToTime(movingZoomed, anchorX)).toBe(anchorTime);
    expect(movingZoomed.playheadUs).toBe(BASE);
  });

  it('never changes playhead time across wheel and pinch zoom steps at various x positions on a fixed view', () => {
    let view = createTimelineView({
      model: 'fixed',
      playheadUs: BASE,
      spanUs: HOUR_US,
      widthPx: 1000,
    });

    for (const [x, deltaY] of [
      [100, 120],
      [250, -80],
      [500, 200],
      [900, -150],
    ]) {
      const nextSpan = zoomSpanByWheel(view.spanUs, deltaY);
      view = zoomViewAroundX(view, nextSpan, x);
      expect(view.playheadUs).toBe(BASE);
      expect(playheadX(view)).toBe(750);
    }

    for (const [x, initDist, curDist] of [
      [80, 120, 240],
      [420, 200, 100],
      [950, 150, 75],
    ]) {
      const nextSpan = zoomSpanByPinch(view.spanUs, initDist, curDist);
      view = zoomViewAroundX(view, nextSpan, x);
      expect(view.playheadUs).toBe(BASE);
      expect(playheadX(view)).toBe(750);
    }
  });

  it('pans in the moving model only when pointer is within 36 px of either end', () => {
    expect(MOVING_EDGE_PAN_MARGIN_PX).toBe(36);
    expect(edgePanFactor(0, 800)).toBe(-1);
    expect(edgePanFactor(18, 800)).toBe(-0.5);
    expect(edgePanFactor(36, 800)).toBe(0);
    expect(edgePanFactor(400, 800)).toBe(0);
    expect(edgePanFactor(764, 800)).toBe(0);
    expect(edgePanFactor(782, 800)).toBe(0.5);
    expect(edgePanFactor(800, 800)).toBe(1);

    const view = createTimelineView({
      model: 'moving',
      playheadUs: BASE - 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 800,
      viewEndUs: BASE,
    });

    // No pan inside the safe middle
    const mid = panMovingView(view, 400, 100);
    expect(mid.startUs).toBe(view.startUs);
    expect(mid.endUs).toBe(view.endUs);

    // Pan left at x = 0 for 100 ms: shift = -1 * 3600s * 0.0009 * 100 = -324 s
    const left = panMovingView(view, 0, 100);
    expect(left.startUs).toBe(view.startUs - 324_000_000);
    expect(left.endUs).toBe(view.endUs - 324_000_000);
    expect(left.playheadUs).toBe(left.startUs);

    // Pan right at x = 800 for 100 ms, capped by now + 4% future margin
    const rightCapped = panMovingView(view, 800, 100, BASE);
    expect(rightCapped.endUs).toBe(BASE + HOUR_US * 0.04);
  });

  it('computes fixed drag delta and picks wide/narrow/overlay layouts at 760 px', () => {
    // Dragging right by 200 px on an 800 px 1h track moves playhead 15 min earlier
    expect(dragFixedPlayheadUs(BASE, 200, HOUR_US, 800)).toBe(BASE - 15 * MIN_US);
    expect(dragFixedPlayheadUs(BASE, -200, HOUR_US, 800)).toBe(BASE + 15 * MIN_US);

    expect(WIDE_LAYOUT_MIN_WIDTH_PX).toBe(760);
    expect(timelineLayout(759)).toBe('narrow');
    expect(timelineLayout(760)).toBe('wide');
    expect(timelineLayout(1024, true)).toBe('overlay');
    expect(timelineLayout(500, true)).toBe('overlay');
  });

  it('returns whole microseconds for every seek time across drag, zoom, snap, fling, jump, and cluster tap', () => {
    const spans = [5 * MIN_US + 7, 1 * HOUR_US + 3, 7 * HOUR_US + 13 * MIN_US + 11, 24 * HOUR_US];
    const widths = [333, 777, 1024];
    const xs = [0, 13.7, 123.4, 299.9, 332.1];
    const bounds = { earliestUs: BASE - 48 * HOUR_US, nowUs: BASE + 1 * HOUR_US };

    for (const model of ['fixed', 'moving'] as const) {
      for (const spanUs of spans) {
        for (const widthPx of widths) {
          const view = createTimelineView({
            model,
            playheadUs: BASE + 0.4,
            spanUs,
            widthPx,
            viewEndUs: model === 'moving' ? BASE + spanUs * 0.13 : undefined,
          });
          expect(Number.isInteger(view.playheadUs)).toBe(true);

          const zPlayhead = zoomViewAroundPlayhead(view, Math.round(spanUs * 1.37));
          expect(Number.isInteger(zPlayhead.playheadUs)).toBe(true);

          for (const x of xs) {
            if (x > widthPx) continue;
            const t = xToTime(view, x);
            expect(Number.isInteger(t)).toBe(true);
            expect(Math.abs(timeToX(view, t) - x)).toBeLessThan(0.01);

            const zX = zoomViewAroundX(view, Math.round(spanUs * 0.73), x);
            expect(Number.isInteger(zX.playheadUs)).toBe(true);

            const dragged = dragFixedPlayheadUs(view.playheadUs, x - 17.3, spanUs, widthPx);
            expect(Number.isInteger(dragged)).toBe(true);

            if (model === 'moving') {
              const panned = panMovingView(view, x, 16.7, bounds.nowUs);
              expect(Number.isInteger(panned.playheadUs)).toBe(true);
            }

            const snapped = snapDragTime({ timeUs: t + 0.3, view, pointer: 'mouse' });
            expect(Number.isInteger(snapped.timeUs)).toBe(true);
          }

          const jumpedOffset = jumpByOffset(view.playheadUs, 33_333_333, bounds);
          expect(Number.isInteger(jumpedOffset.timeUs)).toBe(true);
          const jumpedDay = jumpByDay(view.playheadUs, -1, 'America/Boise', bounds);
          expect(Number.isInteger(jumpedDay.timeUs)).toBe(true);

          const flingPos = flingPositionAt(view.playheadUs, -1_234_567.89, 43.2, bounds);
          const flingState = flingFromPointerVelocity(view.playheadUs, 1.37, spanUs, widthPx, bounds);
          expect(Number.isInteger(flingPos)).toBe(true);
          expect(Number.isInteger(flingState.restTimeUs)).toBe(true);
          expect(Number.isInteger(flingState.startUs)).toBe(true);
        }
      }
    }

    // Cluster tap also yields an integer playheadUs
    const clusterEvents = [
      { id: 'c1', startUs: BASE - 600 * SEC_US, endUs: BASE - 590 * SEC_US, classes: ['person' as const] },
      { id: 'c2', startUs: BASE - 550 * SEC_US, endUs: BASE - 540 * SEC_US, classes: ['vehicle' as const] },
      { id: 'c3', startUs: BASE - 500 * SEC_US, endUs: BASE - 490 * SEC_US, classes: ['animal' as const] },
    ];
    const wideView = createTimelineView({
      model: 'fixed',
      playheadUs: BASE,
      spanUs: 24 * HOUR_US,
      widthPx: 777,
    });
    const { items } = buildTrackItems(clusterEvents, wideView, 'mouse', BASE);
    const pill = items[0] as ClusterPill;
    expect(pill.type).toBe('cluster');
    const tapped = viewForClusterTap(pill, wideView, 'mouse', BASE);
    expect(Number.isInteger(tapped.playheadUs)).toBe(true);
  });
});

describe('panMovingViewByPx', () => {
  // A 1 h view 1200 px wide: one pixel is 3 s.
  const view = createTimelineView({ model: 'moving', playheadUs: BASE, spanUs: HOUR_US, widthPx: 1200, viewEndUs: BASE + 15 * MIN_US });

  it.each([
    { name: '120 px later', deltaPx: 120, endUs: BASE + 21 * MIN_US },
    { name: '120 px earlier', deltaPx: -120, endUs: BASE + 9 * MIN_US },
    { name: 'not at all', deltaPx: 0, endUs: BASE + 15 * MIN_US },
  ])('slides the view $name and keeps the playhead time', ({ deltaPx, endUs }) => {
    const next = panMovingViewByPx(view, deltaPx);
    expect(next).toEqual({ model: 'moving', playheadUs: BASE, spanUs: HOUR_US, widthPx: 1200, startUs: endUs - HOUR_US, endUs });
  });

  it('stops at the live future margin past now', () => {
    // Now 20 min after the playhead: the right end may reach now + 4% of 1 h (2 min 24 s), no further.
    const nowUs = BASE + 20 * MIN_US;
    expect(panMovingViewByPx(view, 120, nowUs).endUs).toBe(BASE + 21 * MIN_US);
    expect(panMovingViewByPx(view, 1200, nowUs).endUs).toBe(nowUs + 144 * SEC_US);
    // Panning back is never held.
    expect(panMovingViewByPx(view, -1200, nowUs).endUs).toBe(BASE + 15 * MIN_US - HOUR_US);
  });
});

describe('moving-model panning back stops at the oldest footage', () => {
  // A 1 h view from 12:45 to 13:45 (BASE is 13:30), 1200 px wide.
  const view = createTimelineView({ model: 'moving', playheadUs: BASE, spanUs: HOUR_US, widthPx: 1200, viewEndUs: BASE + 15 * MIN_US });

  it('holds the left end at the oldest footage', () => {
    const earliestUs = BASE - 2 * HOUR_US;
    expect(panMovingViewByPx(view, -1200, undefined, earliestUs).startUs).toBe(view.startUs - HOUR_US);
    expect(panMovingViewByPx(view, -12_000, undefined, earliestUs).startUs).toBe(earliestUs);
    expect(panMovingView(view, 0, 1_000_000, undefined, earliestUs).startUs).toBe(earliestUs);
    // Panning later is not held by it.
    expect(panMovingViewByPx(view, 120, undefined, earliestUs).endUs).toBe(BASE + 21 * MIN_US);
  });

  it('does not move a view further back that already begins before the oldest footage, nor pull it forward', () => {
    const earliestUs = view.startUs + 10 * MIN_US;
    expect(panMovingViewByPx(view, -1200, undefined, earliestUs)).toEqual(view);
    expect(panMovingView(view, 0, 1_000, undefined, earliestUs)).toEqual({ ...view, playheadUs: view.startUs });
  });

  it('leaves panning back free when the oldest footage is not known', () => {
    expect(panMovingViewByPx(view, -12_000, undefined, null).startUs).toBe(view.startUs - 10 * HOUR_US);
    expect(panMovingView(view, 0, 1_000, undefined, null).startUs).toBe(view.startUs - 0.9 * HOUR_US);
  });
});
