import { describe, expect, it } from 'vitest';
import type { TimelineEvent } from '../src/ui/timeline/events';
import type { PointerKind } from '../src/ui/timeline/sizes';
import {
  LIVE_SNAP_MIN_PX,
  LIVE_SNAP_MIN_US,
  LIVE_SNAP_VIEW_FRACTION,
  liveSnapDistanceUs,
  shouldSnapToLive,
  snapDragTime,
  snapToleranceUs,
} from '../src/ui/timeline/snap';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView } from '../src/ui/timeline/view';

const T0 = Date.parse('2026-12-13T18:00:00Z') * 1_000;

describe('timeline snapping', () => {
  const pointerCases: Array<{ pointer: PointerKind; snapPx: number }> = [
    { pointer: 'mouse', snapPx: 10 },
    { pointer: 'touch', snapPx: 16 },
  ];

  it.each(pointerCases)(
    'snaps to event starts and footage starts within $snapPx px for $pointer',
    ({ pointer, snapPx }) => {
      // 1 h view on 720 px -> 5 s/px. Mouse 10 px = 50 s; Touch 16 px = 80 s.
      const view = createTimelineView({
        model: 'moving',
        playheadUs: T0 + 30 * MIN_US,
        spanUs: HOUR_US,
        widthPx: 720,
        viewEndUs: T0 + HOUR_US,
      });

      const evStart = T0 + 10 * MIN_US;
      const footageStart = T0 + 20 * MIN_US;
      const events: TimelineEvent[] = [
        { id: 'e1', startUs: evStart, endUs: evStart + 30 * SEC_US, classes: ['person'] },
        { id: 'm1', startUs: T0 + 15 * MIN_US, endUs: T0 + 15 * MIN_US + 5 * SEC_US, classes: ['motion'] },
      ];

      const tolSec = snapPx * 5;

      // Exactly within tolerance -> snaps to event start
      const hitEvent = snapDragTime({
        timeUs: evStart + tolSec * SEC_US,
        view,
        pointer,
        events,
        footageStartsUs: [footageStart],
      });
      expect(hitEvent).toEqual({
        timeUs: evStart,
        snapped: true,
        target: { kind: 'event', timeUs: evStart, event: events[0] },
      });

      // Just outside tolerance -> does not snap
      const missEvent = snapDragTime({
        timeUs: evStart + (tolSec + 1) * SEC_US,
        view,
        pointer,
        events,
        footageStartsUs: [footageStart],
      });
      expect(missEvent.snapped).toBe(false);
      expect(missEvent.timeUs).toBe(evStart + (tolSec + 1) * SEC_US);

      // Footage start within tolerance -> snaps to footage start
      const hitFootage = snapDragTime({
        timeUs: footageStart - (tolSec - 5) * SEC_US,
        view,
        pointer,
        events,
        footageStartsUs: [footageStart],
      });
      expect(hitFootage).toEqual({
        timeUs: footageStart,
        snapped: true,
        target: { kind: 'footage', timeUs: footageStart },
      });

      // Plain motion does not act as a snap target
      const ignoreMotion = snapDragTime({
        timeUs: T0 + 15 * MIN_US + 1 * SEC_US,
        view,
        pointer,
        events,
        footageStartsUs: [],
      });
      expect(ignoreMotion.snapped).toBe(false);

      // Holding Alt disables snapping even right on an event start
      const altOff = snapDragTime({
        timeUs: evStart + 5 * SEC_US,
        view,
        pointer,
        altKey: true,
        events,
        footageStartsUs: [footageStart],
      });
      expect(altOff).toEqual({
        timeUs: evStart + 5 * SEC_US,
        snapped: false,
        target: null,
      });
    },
  );

  it('picks the closer candidate when both an event start and footage start are in range', () => {
    const view = createTimelineView({
      model: 'moving',
      playheadUs: T0 + 30 * MIN_US,
      spanUs: HOUR_US,
      widthPx: 720, // 5 s/px -> 10 px = 50 s
      viewEndUs: T0 + HOUR_US,
    });
    const evStart = T0 + 10 * MIN_US;
    const footageStart = T0 + 10 * MIN_US + 20 * SEC_US;
    const events: TimelineEvent[] = [
      { id: 'e1', startUs: evStart, endUs: evStart + 10 * SEC_US, classes: ['vehicle'] },
    ];

    const closerToFootage = snapDragTime({
      timeUs: T0 + 10 * MIN_US + 15 * SEC_US,
      view,
      pointer: 'mouse',
      events,
      footageStartsUs: [footageStart],
    });
    expect(closerToFootage.target).toEqual({ kind: 'footage', timeUs: footageStart });

    const exactTie = snapDragTime({
      timeUs: T0 + 10 * MIN_US + 10 * SEC_US,
      view,
      pointer: 'mouse',
      events,
      footageStartsUs: [footageStart],
    });
    expect(exactTie.target?.kind).toBe('event');
  });

  const liveSnapCases: Array<{
    name: string;
    spanUs: number;
    widthPx: number;
    expectedUs: number;
  }> = [
    {
      name: '2% of view dominates (1 h on 1000 px: 72 s > 57.6 s > 1.5 s)',
      spanUs: 1 * HOUR_US,
      widthPx: 1000,
      expectedUs: 72 * SEC_US,
    },
    {
      name: '16 px dominates (1 h on 400 px: 144 s > 72 s > 1.5 s)',
      spanUs: 1 * HOUR_US,
      widthPx: 400,
      expectedUs: 144 * SEC_US,
    },
    {
      name: 'at minimum allowed span (5 min) on 1000 px, 2% (6 s) still beats the 1.5 s floor',
      spanUs: 5 * MIN_US,
      widthPx: 1000,
      expectedUs: 6 * SEC_US,
    },
    {
      name: 'at minimum allowed span (5 min) on 400 px, 16 px (12 s) beats 2% (6 s) and 1.5 s',
      spanUs: 5 * MIN_US,
      widthPx: 400,
      expectedUs: 12 * SEC_US,
    },
  ];

  it.each(liveSnapCases)(
    'computes live snap distance at each limit: $name',
    ({ spanUs, widthPx, expectedUs }) => {
      expect(LIVE_SNAP_VIEW_FRACTION).toBe(0.02);
      expect(LIVE_SNAP_MIN_PX).toBe(16);
      expect(LIVE_SNAP_MIN_US).toBe(1_500_000);

      expect(liveSnapDistanceUs(spanUs, widthPx)).toBeCloseTo(expectedUs, 3);
      expect(shouldSnapToLive(T0 - expectedUs, T0, spanUs, widthPx)).toBe(true);
      expect(shouldSnapToLive(T0 - expectedUs - 1, T0, spanUs, widthPx)).toBe(false);
      // Releasing past now also goes live
      expect(shouldSnapToLive(T0 + 5 * SEC_US, T0, spanUs, widthPx)).toBe(true);
    },
  );
});

describe('the snap distance in time', () => {
  it('is the pointer snap distance at the view scale', () => {
    const view = createTimelineView({ model: 'fixed', playheadUs: T0, spanUs: HOUR_US, widthPx: 1200 });
    // 3 s a pixel: 10 px with a mouse, 16 px on touch.
    expect(snapToleranceUs(view, 'mouse')).toBe(30 * SEC_US);
    expect(snapToleranceUs(view, 'touch')).toBe(48 * SEC_US);
    // A start exactly that far away still snaps, and one a microsecond further does not.
    expect(snapDragTime({ timeUs: T0, view, pointer: 'mouse', footageStartsUs: [T0 + 30 * SEC_US] }).snapped).toBe(true);
    expect(snapDragTime({ timeUs: T0, view, pointer: 'mouse', footageStartsUs: [T0 + 30 * SEC_US + 1] }).snapped).toBe(false);
  });
});
