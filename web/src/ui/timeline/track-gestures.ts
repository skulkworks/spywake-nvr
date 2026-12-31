/**
 * Gestures on the timeline track ("Dragging: preview card, jump on release"), as a plain state
 * machine with no DOM in it: pointer, wheel and trackpad-scale inputs go in with their times, and each call returns the
 * view to show and what to tell the track's parent. The component (GestureTrack.svelte) feeds it browser events and
 * animation frames; the tests feed it tables.
 *
 * Every number and decision comes from the timeline model (view, zoom, snap, fling, jumps, sizes). What the machine
 * adds is the order of things:
 *
 * - A press that moves less than the drag slop and is let go is a tap: it commits the time under the pointer. Past the
 *   slop it is a drag: in the fixed model the track slides under the pointer (the playhead stays three quarters along);
 *   in the moving model the playhead follows the pointer and the view pans while the pointer is near either end.
 * - While dragging, the playhead snaps to footage starts within the snap distance unless Alt is held, and it is held
 *   between the oldest footage and now.
 * - A release within the live snap distance of now goes live; otherwise the time under the playhead is committed. A
 *   fast release in the fixed model glides with the model's friction and commits where it stops; a press during the
 *   glide stops it there. Under reduced motion there is no glide.
 * - Two pointers pinch: around the playhead in the fixed model, around the first midpoint in the moving model.
 * - A vertical wheel zooms; a horizontal wheel pans, and in the fixed model commits once, 350 ms after it last moved.
 * - A gesture that is taken away (a cancelled pointer, lost capture, focus or visibility lost) puts back the view it
 *   started from and commits nothing.
 * - A mouse moving over the track with no button held and no gesture under way hovers: the machine
 *   reports where it is and the time under it, again when the view or now moves that time, and reports the hover's
 *   end when the pointer leaves, any press begins, a gesture starts, everything is taken away or the machine is
 *   disposed. A pen or a finger never hovers.
 *
 * One gesture from its first press (or wheel pan) to its commit is a session: however many presses, drags and glides
 * it takes, it ends with exactly one commit or one go-live, or, taken away, with neither.
 */
import { coverageInRange, footageStartTimes, type CoverageHistory } from './coverage';
import {
  buildTrackItems,
  computeHitZones,
  computeMotionHitZones,
  hitTestTrackLayout,
  viewForClusterTap,
  type ClusterPill,
  type PlainMotionSetting,
  type TimelineEvent,
  type TrackHit,
  type TrackItemsLayout,
} from './events';
import { flingFromPointerVelocity, flingPositionAt, FLING_VELOCITY_SAMPLES, releaseVelocityPxPerMs, type FlingState, type PointerSample } from './fling';
import { clampTimeToBounds, type TimeBounds } from './jumps';
import { timelineSizes, type PointerKind } from './sizes';
import { shouldSnapToLive, snapDragTime, snapToleranceUs } from './snap';
import type { KnobState } from './track-scene';
import { clamp } from './units';
import {
  createTimelineView,
  dragFixedPlayheadUs,
  edgePanFactor,
  panMovingView,
  panMovingViewByPx,
  xToTime,
  zoomViewAroundPlayhead,
  zoomViewAroundX,
  type TimelineView,
} from './view';
import { WHEEL_PAN_COMMIT_DELAY_MS, wheelDeltaPx, wheelIntent, zoomSpanByPinch, zoomSpanByWheel } from './zoom';

/** The longest step an edge pan takes in one animation frame, so a late frame does not jump (prototype timeline.js). */
export const GESTURE_FRAME_MAX_MS = 100;

export type { KnobState };

/** What the machine needs from its surroundings at each input. */
export interface GestureContext {
  /** The view on screen, at the track's measured width. Read when a session starts; the machine keeps its own after. */
  readonly view: TimelineView;
  readonly nowUs: number;
  /** The same prepared coverage the track draws: its oldest footage bounds the playhead, its starts are snap targets. */
  readonly coverage: CoverageHistory;
  readonly reducedMotion: boolean;
  /** True while the parent shows live. */
  readonly live: boolean;
  /** Events drawn on the track: tap targets (marks, cluster pills, motion ticks) and drag snap targets. */
  readonly events?: readonly TimelineEvent[];
  /** Track layout pointer kind (mouse or touch) for matching drawn marks and cluster pills. */
  readonly pointer?: PointerKind;
  /** Plain motion setting: `'listed'` widens motion tick hit zones; `'faint'` (default) keeps them tight. */
  readonly plainMotion?: PlainMotionSetting;
  /** Optional already-built layout from `TimelineTrack.getLayout()` so taps avoid rebuilding items. */
  readonly layout?: TrackItemsLayout;
}

export interface GesturePointer {
  readonly id: number;
  readonly kind: 'mouse' | 'pen' | 'touch';
  /** The button that changed: 0 for the primary button (and every touch). */
  readonly button: number;
  /** The buttons held, as PointerEvent.buttons: bit 1 is the primary button, a pen's tip, or a finger on the glass. */
  readonly buttons: number;
  /** CSS pixels from the track's left edge. */
  readonly x: number;
  /** CSS pixels from the track's top edge (only a pinch's distance uses it). */
  readonly y: number;
  /** Milliseconds, on the same clock as frames and wheels. */
  readonly t: number;
  readonly altKey: boolean;
}

export interface GestureWheel {
  readonly x: number;
  readonly t: number;
  readonly deltaX: number;
  readonly deltaY: number;
  /** WheelEvent.deltaMode: 0 pixels, 1 lines, 2 pages. */
  readonly deltaMode: number;
  readonly ctrlKey: boolean;
  readonly shiftKey: boolean;
}

export type GestureReport =
  /** The time under the playhead while dragging, gliding or wheel-panning, each time it or its snap changes. */
  | { readonly kind: 'scrub'; readonly timeUs: number; readonly snapped: boolean; readonly event?: TimelineEvent }
  /** Scrubbing is over (a commit, a go-live or nothing follows in the same step). */
  | { readonly kind: 'scrub-end' }
  /** `tap`: a press let go where it was, beside the events, and not a drag or the end of a glide. */
  | { readonly kind: 'commit'; readonly timeUs: number; readonly event?: TimelineEvent; readonly tap?: true }
  | { readonly kind: 'live'; readonly tap?: true }
  /** The gesture was taken away, or a drag gave way to a pinch: all is as when it began. */
  | { readonly kind: 'cancel' }
  /** A tap or click picked an event mark or plain motion tick. */
  | { readonly kind: 'pick'; readonly event: TimelineEvent }
  /** A tap or click hit a cluster pill, with the view that separates its marks. */
  | { readonly kind: 'cluster'; readonly cluster: ClusterPill; readonly view: TimelineView }
  /** A mouse hovering over the track: its x in CSS pixels from the track's left edge (0 to the track's width) and the time under it. */
  | { readonly kind: 'hover'; readonly x: number; readonly timeUs: number }
  /** The hover is over. */
  | { readonly kind: 'hover-end' };

/** Where a hovering mouse is and the time under it. */
export interface HoverPoint {
  readonly x: number;
  readonly timeUs: number;
}

export interface GestureStep {
  /** The view to show now, or null when it did not change. */
  readonly view: TimelineView | null;
  readonly reports: readonly GestureReport[];
}

/** A glide under way: the model's fling, when it began, and the bounds it was worked out against. */
export interface GlideInfo {
  readonly fling: FlingState;
  readonly startedMs: number;
  /** The pointer's speed at release, px/ms, from which the fling was built. */
  readonly releasePxPerMs: number;
}

interface Press {
  readonly kind: 'press';
  readonly id: number;
  readonly pointer: GesturePointer['kind'];
  /** The sizes for this pointer: a finger gets the touch drag slop and snap distance, a mouse or a pen the mouse ones. */
  readonly sizes: PointerKind;
  readonly x0: number;
  /** The view when this press began; a drag is worked out from it. */
  readonly base: TimelineView;
  /** Where a glide this press stopped had got to: a tap then commits that time, not the time under the pointer. */
  readonly stoppedAtUs: number | null;
  lastX: number;
  lastY: number;
  altKey: boolean;
  dragging: boolean;
  samples: PointerSample[];
  /** Moving model: when the edge pan last stepped, or null while the pointer is away from both ends. */
  panAtMs: number | null;
  /** The last drag pushed against now: a release goes live, however long the clock has run since. */
  atNow: boolean;
  /**
   * Moving model: the edge pan reached its limit (now's margin, or the oldest footage) and stopped asking for frames,
   * at this now and oldest footage; null while it can still move. A pointer move or a new limit starts it again.
   */
  parked: { readonly nowUs: number; readonly earliestUs: number | null } | null;
}

interface Glide extends GlideInfo {
  readonly kind: 'glide';
  readonly bounds: TimeBounds;
}

interface WheelPan {
  readonly kind: 'wheel';
  timeUs: number;
  dueAtMs: number;
}

interface Pinch {
  readonly kind: 'pinch';
  /** The two pointers, or none for a trackpad scale gesture. */
  readonly ids: readonly number[];
  readonly at: Map<number, Spot>;
  readonly dist0: number;
  /** The horizontal midpoint between the fingers when the pinch began: the moving model zooms around it. */
  readonly mid0: number;
  readonly base: TimelineView;
}

/**
 * After a pinch, while some of its fingers are still down: their moves do nothing, and the state ends when the last is
 * up or cancelled, or everything is taken away. Any other input (a new press of any kind, a wheel, a scale gesture)
 * treats the fingers left over as gone and is handled as it would be with nothing down, so a lost pointer can never
 * leave the track dead.
 */
interface AfterPinch {
  readonly kind: 'after-pinch';
  readonly ids: Set<number>;
}

type Phase = { readonly kind: 'idle' } | Press | Glide | WheelPan | Pinch | AfterPinch;

interface Spot {
  readonly x: number;
  readonly y: number;
}

/** The distance between two fingers, in two dimensions: fingers stacked one above the other are still apart. */
function spread(pts: Map<number, Spot>, ids: readonly number[]): number {
  const [a, b] = ids.map((id) => pts.get(id) ?? { x: 0, y: 0 });
  return Math.hypot(a.x - b.x, a.y - b.y);
}

const IDLE: Phase = { kind: 'idle' };

function boundsOf(ctx: GestureContext): TimeBounds {
  return { earliestUs: ctx.coverage.earliestUs, nowUs: ctx.nowUs };
}

function fixedAt(view: TimelineView, playheadUs: number): TimelineView {
  return createTimelineView({ model: 'fixed', playheadUs, spanUs: view.spanUs, widthPx: view.widthPx });
}

/**
 * The view with the playhead moved on to now for a drag held there: the fixed model slides the track; the moving model
 * moves the playhead, and slides the track only if now has left it (run past its right end, or been set back before
 * its left end by a clock correction), so the playhead stays on it.
 */
function heldAtNow(view: TimelineView, nowUs: number): TimelineView {
  if (view.model === 'fixed' || (nowUs >= view.startUs && nowUs <= view.endUs)) return withPlayhead(view, nowUs);
  return createTimelineView({ model: 'moving', playheadUs: nowUs, spanUs: view.spanUs, widthPx: view.widthPx, viewEndUs: nowUs });
}

/** The view with the playhead at `timeUs`: the fixed model slides the track; the moving model moves the playhead. */
function withPlayhead(view: TimelineView, timeUs: number): TimelineView {
  return view.model === 'fixed' ? fixedAt(view, timeUs) : { ...view, playheadUs: timeUs };
}

function liveView(view: TimelineView, nowUs: number): TimelineView {
  return createTimelineView({ model: view.model, playheadUs: nowUs, spanUs: view.spanUs, widthPx: view.widthPx, live: true });
}

export class TrackGestures {
  private phase: Phase = IDLE;
  /** The view the current session started from, put back if the session is taken away. */
  private origin: TimelineView | null = null;
  /** The machine's own view during a session. */
  private view: TimelineView | null = null;
  /** The last scrub reported in this session, or null when none has been. */
  private scrubbed: { timeUs: number; snapped: boolean; event?: TimelineEvent } | null = null;
  /** The hover reported last, or null while nothing hovers. */
  private hovered: HoverPoint | null = null;

  private out: { view: TimelineView | null; reports: GestureReport[] } = { view: null, reports: [] };
  /** The track's width at the last input. */
  private widthPx = 0;

  /** True while a press, drag, glide, pinch or wheel pan is under way: the machine owns the view until it ends. */
  get busy(): boolean {
    const k = this.phase.kind;
    return k === 'press' || k === 'glide' || k === 'wheel' || k === 'pinch';
  }

  /**
   * True while any pointer the machine is following may still be down, or a gesture is under way: the window and the
   * document should be watched, so that losing focus or the tab being hidden can take it all away.
   */
  get watching(): boolean {
    return this.phase.kind !== 'idle' || this.hovered !== null;
  }

  /** Where the mouse hovers and the time under it, or null. */
  get hover(): HoverPoint | null {
    return this.hovered;
  }

  /** True while a pointer is held on the track (a press, a drag, a pinch, or fingers left down after one). */
  get holding(): boolean {
    const k = this.phase.kind;
    return k === 'press' || k === 'pinch' || k === 'after-pinch';
  }

  get knob(): KnobState {
    const p = this.phase;
    if (p.kind === 'press') return p.dragging && this.scrubbed?.snapped ? 'snapped' : 'pressed';
    return p.kind === 'glide' || p.kind === 'wheel' ? 'pressed' : 'rest';
  }

  /** The time under the playhead and whether it is snapped, while scrubbing; null otherwise. */
  get scrub(): { readonly timeUs: number; readonly snapped: boolean; readonly event?: TimelineEvent } | null {
    return this.scrubbed;
  }

  /** The glide under way, if any. */
  get glide(): GlideInfo | null {
    return this.phase.kind === 'glide' ? this.phase : null;
  }

  /** True while the machine needs an animation frame: a glide, or an edge pan with the pointer near an end. */
  get wantsFrame(): boolean {
    const p = this.phase;
    return p.kind === 'glide' || (p.kind === 'press' && p.panAtMs !== null && p.parked === null);
  }

  /** When the machine needs its timer called (a wheel pan's commit), or null. */
  get timerDueAtMs(): number | null {
    return this.phase.kind === 'wheel' ? this.phase.dueAtMs : null;
  }

  down(p: GesturePointer, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    // Any press ends a hover, whichever button.
    this.endHover();
    if (p.kind !== 'touch' && p.button !== 0) return this.finish();
    if (this.phase.kind === 'after-pinch' && !this.phase.ids.has(p.id)) this.phase = IDLE;
    const ph = this.phase;
    switch (ph.kind) {
      case 'idle':
        this.startSession(ctx.view);
        this.phase = this.press(p, ctx.view, null);
        break;
      case 'wheel': {
        // Touching the track ends a wheel pan where it is; the press starts a new session.
        this.end(ph.timeUs, ctx);
        const view = this.current(ctx);
        this.startSession(view);
        this.phase = this.press(p, view, null);
        break;
      }
      case 'glide': {
        // The glide stops where it is; the session goes on with this press.
        const at = this.current(ctx).playheadUs;
        this.phase = this.press(p, this.current(ctx), at);
        break;
      }
      case 'press':
        // Only two fingers pinch: a mouse, a pen, or a finger landing beside one, leaves the press as it is.
        if (p.kind !== 'touch' || ph.pointer !== 'touch' || p.id === ph.id) break;
        // A second finger: a glide this press stopped is committed where it stopped; a fresh drag is abandoned and the
        // view goes back to where the press began. Then the two pinch.
        if (ph.stoppedAtUs !== null) {
          this.end(ph.stoppedAtUs, ctx);
        } else {
          this.endScrub();
          this.setView(ph.base);
          if (ph.dragging) this.out.reports.push({ kind: 'cancel' });
          this.phase = IDLE;
          this.origin = null;
        }
        this.startPinch([ph.id, p.id], new Map([[ph.id, { x: ph.lastX, y: ph.lastY }], [p.id, { x: p.x, y: p.y }]]), (ph.lastX + p.x) / 2, ctx);
        break;
      case 'after-pinch':
      case 'pinch':
        break;
    }
    return this.finish();
  }

  move(p: GesturePointer, ctx: GestureContext): GestureStep {
    const ph = this.phase;
    // A browser sends pointerup only when the last button is let go: the primary button let go while another is
    // held arrives as a move without it, and ends the press as a release would.
    if (ph.kind === 'press' && p.id === ph.id && p.kind !== 'touch' && (p.buttons & 1) === 0) return this.up(p, ctx);
    this.begin(ctx);
    if (ph.kind === 'press' && p.id === ph.id) {
      ph.samples.push({ x: p.x, t: p.t });
      if (ph.samples.length > FLING_VELOCITY_SAMPLES) ph.samples.shift();
      ph.lastX = p.x;
      ph.lastY = p.y;
      if (ph.parked) {
        // Parked at the limit: the pan looks again from this move, not from the frame it stopped at.
        ph.parked = null;
        ph.panAtMs = p.t;
      }
      ph.altKey = p.altKey;
      if (!ph.dragging && Math.abs(p.x - ph.x0) > timelineSizes(ph.sizes).dragStartSlop) ph.dragging = true;
      if (ph.dragging) this.drag(ph, p.t, ctx);
    } else if (ph.kind === 'pinch' && ph.at.has(p.id)) {
      ph.at.set(p.id, { x: p.x, y: p.y });
      this.pinchTo(ph, spread(ph.at, ph.ids), ctx);
    }
    return this.finish();
  }

  up(p: GesturePointer, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    const ph = this.phase;
    if (ph.kind === 'press' && p.id === ph.id) {
      if (!ph.dragging) {
        if (ph.stoppedAtUs !== null) {
          this.end(ph.stoppedAtUs, ctx);
        } else {
          const view = this.current(ctx);
          const hit = this.hitAt(view, ph, p.x, ctx);
          if (hit) {
            this.endScrub();
            if (hit.type === 'cluster') {
              const target = viewForClusterTap(hit, view, ctx.pointer ?? ph.sizes, ctx.nowUs);
              this.out.reports.push({ kind: 'cluster', cluster: hit, view: target });
            } else {
              this.out.reports.push({ kind: 'pick', event: hit.event });
            }
            this.phase = IDLE;
            this.origin = null;
            this.view = null;
          } else {
            this.end(clampTimeToBounds(xToTime(view, p.x), boundsOf(ctx)), ctx, undefined, true);
          }
        }
      } else {
        this.release(ph, p.t, ctx);
      }
    } else if (ph.kind === 'pinch' && ph.at.has(p.id)) {
      this.phase = { kind: 'after-pinch', ids: new Set(ph.ids.filter((id) => id !== p.id)) };
      this.origin = null;
      this.view = null;
    } else if (ph.kind === 'after-pinch') {
      ph.ids.delete(p.id);
      if (ph.ids.size === 0) this.phase = IDLE;
    }
    return this.finish();
  }

  /**
   * Takes the gesture away: `id` is a cancelled pointer or one whose capture was lost (ignored unless it is part of
   * the gesture); null is everything (the window lost focus, the tab was hidden). The view goes back to where the
   * session began and nothing is committed.
   */
  cancel(id: number | null, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    const ph = this.phase;
    if (ph.kind === 'after-pinch') {
      if (id !== null) ph.ids.delete(id);
      if (id === null || ph.ids.size === 0) this.phase = IDLE;
    } else if (id === null) {
      if (ph.kind !== 'idle') this.takeAway(ctx);
      this.endHover();
    } else if ((ph.kind === 'press' && ph.id === id) || (ph.kind === 'pinch' && ph.at.has(id))) {
      // A glide or a wheel pan has no pointer down: only everything going (focus, visibility) takes it away.
      this.takeAway(ctx);
    }
    return this.finish();
  }

  wheel(w: GestureWheel, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    if (this.phase.kind === 'after-pinch') this.phase = IDLE;
    let ph = this.phase;
    if (ph.kind === 'press' || ph.kind === 'pinch') return this.finish();
    const width = ctx.view.widthPx;
    const intent = wheelIntent(wheelDeltaPx(w.deltaX, w.deltaMode, width), wheelDeltaPx(w.deltaY, w.deltaMode, width), w.shiftKey);
    if (intent.deltaPx === 0) return this.finish();
    // Already live, a wheel towards the future has nowhere to go: no session, no scrub, the playhead stays live.
    if (ph.kind === 'idle' && ctx.live && intent.kind === 'pan' && intent.deltaPx > 0) return this.finish();
    if (ph.kind === 'glide') {
      // A wheel stops a glide where it is; the session goes on as a wheel pan from there.
      ph = this.phase = { kind: 'wheel', timeUs: this.current(ctx).playheadUs, dueAtMs: w.t + WHEEL_PAN_COMMIT_DELAY_MS };
    }
    const view = this.current(ctx);
    if (intent.kind === 'zoom') {
      const spanUs = zoomSpanByWheel(view.spanUs, intent.deltaPx, w.ctrlKey);
      this.setView(view.model === 'fixed' ? zoomViewAroundPlayhead(view, spanUs) : zoomViewAroundX(view, spanUs, w.x, ctx.nowUs));
    } else if (view.model === 'moving') {
      this.setView(panMovingViewByPx(view, intent.deltaPx, ctx.nowUs, ctx.coverage.earliestUs));
    } else {
      if (ph.kind === 'idle') this.startSession(view);
      const from = ph.kind === 'wheel' ? ph.timeUs : view.playheadUs;
      const timeUs = clampTimeToBounds(dragFixedPlayheadUs(from, -intent.deltaPx, view.spanUs, view.widthPx), boundsOf(ctx));
      this.phase = { kind: 'wheel', timeUs, dueAtMs: w.t + WHEEL_PAN_COMMIT_DELAY_MS };
      this.setView(fixedAt(view, timeUs));
      this.report(timeUs, false);
    }
    return this.finish();
  }

  /** A trackpad scale gesture began (Safari's gesturestart) with the pointer at `x`. */
  scaleStart(x: number, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    if (this.phase.kind === 'after-pinch') this.phase = IDLE;
    if (this.phase.kind === 'idle') this.startPinch([], new Map(), x, ctx);
    return this.finish();
  }

  /** The trackpad scale gesture's scale since it began (Safari's gesturechange): above 1 zooms in. */
  scale(scale: number, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    const ph = this.phase;
    if (ph.kind === 'pinch' && ph.ids.length === 0 && Number.isFinite(scale) && scale > 0) this.pinchTo(ph, ph.dist0 * scale, ctx);
    return this.finish();
  }

  /** The trackpad scale gesture ended (Safari's gestureend). */
  scaleEnd(): GestureStep {
    this.begin();
    if (this.phase.kind === 'pinch' && this.phase.ids.length === 0) {
      this.phase = IDLE;
      this.origin = null;
      this.view = null;
    }
    return this.finish();
  }

  /** An animation frame at `t`: steps a glide or an edge pan. */
  frame(t: number, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    const ph = this.phase;
    if (ph.kind === 'glide') {
      const { fling } = ph;
      const elapsed = Math.max(0, t - ph.startedMs);
      if (elapsed >= fling.durationMs) {
        this.end(fling.restTimeUs, ctx);
      } else {
        const free = flingPositionAt(fling.startUs, fling.velocityUsPerMs, elapsed);
        const at = flingPositionAt(fling.startUs, fling.velocityUsPerMs, elapsed, ph.bounds);
        if (at !== free) {
          // It reached the oldest footage or now: it stops there.
          this.end(at, ctx);
        } else {
          this.setView(fixedAt(this.current(ctx), at));
          this.report(at, false);
        }
      }
    } else if (ph.kind === 'press' && ph.panAtMs !== null) {
      const dt = clamp(t - ph.panAtMs, 0, GESTURE_FRAME_MAX_MS);
      ph.panAtMs = t;
      const before = this.current(ctx);
      const panned = panMovingView(before, ph.lastX, dt, ctx.nowUs, ctx.coverage.earliestUs);
      // A step with time in it that moved nothing is at the limit. (A frame stamped before the move that started the
      // pan, which is common, steps no time and says nothing.)
      if (dt > 0 && panned.endUs === before.endUs) ph.parked = { nowUs: ctx.nowUs, earliestUs: ctx.coverage.earliestUs };
      this.setView(panned);
      this.drag(ph, t, ctx);
    }
    return this.finish();
  }

  /**
   * Now or the coverage changed (at `t`): an edge pan parked at its limit looks again, from `t`, since the limit may
   * have moved.
   */
  surroundings(t: number, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    const ph = this.phase;
    if (ph.kind === 'press' && ph.parked && (ph.parked.nowUs !== ctx.nowUs || ph.parked.earliestUs !== ctx.coverage.earliestUs)) {
      ph.parked = null;
      ph.panAtMs = t;
    }
    // A drag held against now stays at now as the clock runs: letting go goes live, so the playhead and what is
    // reported say so too, however long the pointer stays still.
    if (ph.kind === 'press' && ph.dragging && ph.atNow) {
      const view = this.current(ctx);
      if (view.playheadUs !== ctx.nowUs) {
        this.setView(heldAtNow(view, ctx.nowUs));
        this.report(ctx.nowUs, false);
      }
    }
    return this.finish();
  }

  /** The timer at `t`: commits a wheel pan once its delay has passed. */
  timer(t: number, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    const ph = this.phase;
    if (ph.kind === 'wheel' && t >= ph.dueAtMs) this.end(ph.timeUs, ctx);
    return this.finish();
  }

  /**
   * The parent put a view of its own in place during a gesture (another camera, a key, a new case): the gesture ends
   * there with nothing committed, and gives out no view, so the parent's stands. Nothing that comes after (a frame,
   * the timer, the pointer moving on) belongs to it any more.
   */
  abandon(ctx: GestureContext): GestureStep {
    this.begin(ctx);
    if (this.busy) {
      this.endScrub();
      this.phase = IDLE;
      this.origin = null;
      this.view = null;
    }
    return this.finish();
  }

  /**
   * A pointer moved over the track while no gesture is under way. A mouse with no button held hovers there; a mouse
   * with a button held (pressed somewhere else and brought in) does not, and ends a hover. A pen or a finger is
   * ignored.
   */
  hoverMove(p: GesturePointer, ctx: GestureContext): GestureStep {
    this.begin(ctx);
    if (p.kind === 'mouse' && this.phase.kind === 'idle') {
      if (p.buttons === 0) this.setHover(p.x, ctx);
      else this.endHover();
    }
    return this.finish();
  }

  /** A pointer left the track: a mouse's hover ends. */
  leave(p: Pick<GesturePointer, 'kind'>): GestureStep {
    this.begin();
    if (p.kind === 'mouse') this.endHover();
    return this.finish();
  }

  /**
   * The view, its width or now changed under a resting mouse: the time under it is reported again if it moved. A
   * track narrowed so that the mouse's place is no longer on it ends the hover.
   */
  rehover(ctx: GestureContext): GestureStep {
    this.begin(ctx);
    if (this.hovered && this.phase.kind === 'idle') {
      if (this.hovered.x > ctx.view.widthPx) this.endHover();
      else this.setHover(this.hovered.x, ctx);
    }
    return this.finish();
  }

  /** Forgets everything (the component is going away); the only report is a hover's end. */
  dispose(): GestureStep {
    this.begin();
    this.phase = IDLE;
    this.origin = null;
    this.view = null;
    this.scrubbed = null;
    this.endHover();
    return this.finish();
  }

  // --- inside ---

  /** Starts a step. With the context, the track's width is taken from it: every view the step gives out has it. */
  private begin(ctx?: GestureContext): void {
    this.out = { view: null, reports: [] };
    if (ctx) this.widthPx = ctx.view.widthPx;
  }

  /** The view at the track's current width (a resize during a gesture carries on at the new width). */
  private fit(view: TimelineView): TimelineView {
    return this.widthPx > 0 && view.widthPx !== this.widthPx ? { ...view, widthPx: this.widthPx } : view;
  }

  private finish(): GestureStep {
    // No hover while a gesture is under way, however it started (a press, a wheel pan, a pinch, a scale gesture); its
    // end comes before anything the gesture reported.
    if (this.busy && this.hovered) {
      this.hovered = null;
      this.out.reports.unshift({ kind: 'hover-end' });
    }
    return this.out;
  }

  /** Hovers at `x`, held to the track (0 to its width): a hover point is always one the track can draw a hairline at. */
  private setHover(px: number, ctx: GestureContext): void {
    const view = ctx.view;
    const x = clamp(px, 0, view.widthPx);
    const timeUs = xToTime(view, x);
    const last = this.hovered;
    if (last && last.x === x && last.timeUs === timeUs) return;
    this.hovered = { x, timeUs };
    this.out.reports.push({ kind: 'hover', x, timeUs });
  }

  private endHover(): void {
    if (this.hovered) this.out.reports.push({ kind: 'hover-end' });
    this.hovered = null;
  }

  /** The view as it stands: the machine's own during a session, else what this step set, else the parent's. */
  private current(ctx: GestureContext): TimelineView {
    return this.fit((this.busy ? this.view : null) ?? this.out.view ?? ctx.view);
  }

  private setView(view: TimelineView): void {
    this.view = this.fit(view);
    this.out.view = this.view;
  }

  private startSession(view: TimelineView): void {
    this.origin = view;
    this.view = view;
    this.scrubbed = null;
  }

  private press(p: GesturePointer, base: TimelineView, stoppedAtUs: number | null): Press {
    return {
      kind: 'press',
      id: p.id,
      pointer: p.kind,
      sizes: p.kind === 'touch' ? 'touch' : 'mouse',
      x0: p.x,
      base,
      stoppedAtUs,
      lastX: p.x,
      lastY: p.y,
      altKey: p.altKey,
      dragging: false,
      samples: [{ x: p.x, t: p.t }],
      panAtMs: null,
      atNow: false,
      parked: null,
    };
  }

  /** Two pointers `at` their spots (none for a trackpad scale gesture, whose distances are in track widths), around `mid0`. */
  private startPinch(ids: number[], at: Map<number, Spot>, mid0: number, ctx: GestureContext): void {
    const view = this.current(ctx);
    this.startSession(view);
    this.phase = {
      kind: 'pinch',
      ids,
      at,
      dist0: ids.length === 2 ? spread(at, ids) : view.widthPx,
      mid0,
      base: view,
    };
  }

  private pinchTo(ph: Pinch, dist: number, ctx: GestureContext): void {
    const spanUs = zoomSpanByPinch(ph.base.spanUs, ph.dist0, dist);
    this.setView(
      ph.base.model === 'fixed'
        ? zoomViewAroundPlayhead(ph.base, spanUs)
        : zoomViewAroundX(ph.base, spanUs, ph.mid0, ctx.nowUs),
    );
  }

  /** Hit-tests a tap against drawn marks, cluster pills and motion ticks, using the pointer's hit width. */
  private hitAt(view: TimelineView, ph: Press, x: number, ctx: GestureContext): TrackHit | null {
    const events = ctx.events;
    if (!events || events.length === 0) return null;
    const layoutPointer = ctx.pointer ?? ph.sizes;
    const plainMotion = ctx.plainMotion ?? 'faint';
    const layout = ctx.layout ?? buildTrackItems(events, view, layoutPointer, ctx.nowUs, plainMotion);
    const hitLayout =
      ph.sizes === layoutPointer
        ? layout
        : {
            items: computeHitZones(layout.items, ph.sizes),
            motionTicks: computeMotionHitZones(layout.motionTicks, ph.sizes, plainMotion),
          };
    return hitTestTrackLayout(hitLayout, x) ?? hitTestTrackLayout(hitLayout, ph.x0);
  }

  /** Works out the playhead for a drag at the press's last position, held to the bounds and snapped. */
  private drag(ph: Press, t: number, ctx: GestureContext): void {
    const bounds = boundsOf(ctx);
    const view = this.current(ctx);
    let raw: number;
    if (view.model === 'fixed') {
      raw = dragFixedPlayheadUs(ph.base.playheadUs, ph.lastX - ph.x0, ph.base.spanUs, ph.base.widthPx);
    } else {
      raw = xToTime(view, clamp(ph.lastX, 0, view.widthPx));
      const edge = edgePanFactor(ph.lastX, view.widthPx) !== 0;
      if (!edge) ph.panAtMs = null;
      else if (ph.panAtMs === null) ph.panAtMs = t;
    }
    const held = clampTimeToBounds(raw, bounds);
    ph.atNow = raw >= bounds.nowUs;
    // The footage and event starts within the snap distance of the held time, wherever the view was before this move.
    const tolUs = snapToleranceUs(view, ph.sizes);
    const near = coverageInRange(ctx.coverage, ctx.nowUs, held - tolUs, held + tolUs);
    const snap = snapDragTime({
      timeUs: held,
      view,
      pointer: ph.sizes,
      altKey: ph.altKey,
      events: ctx.events,
      footageStartsUs: footageStartTimes(near),
    });
    const snappedEvent = snap.target?.kind === 'event' ? snap.target.event : undefined;
    this.setView(withPlayhead(view, snap.timeUs));
    this.report(snap.timeUs, snap.snapped, snappedEvent);
  }

  private release(ph: Press, t: number, ctx: GestureContext): void {
    if (ph.atNow) return this.end(ctx.nowUs, ctx);
    const view = this.current(ctx);
    const timeUs = view.playheadUs;
    if (view.model === 'fixed' && !ctx.reducedMotion) {
      const releasePxPerMs = releaseVelocityPxPerMs(ph.samples, t);
      const bounds = boundsOf(ctx);
      const fling = flingFromPointerVelocity(timeUs, releasePxPerMs, view.spanUs, view.widthPx, bounds);
      if (fling.active) {
        this.phase = { kind: 'glide', fling, startedMs: t, releasePxPerMs, bounds };
        // Gliding is never snapped.
        this.report(timeUs, false);
        return;
      }
    }
    const snappedEvent = this.scrubbed?.event;
    this.end(timeUs, ctx, snappedEvent);
  }

  private report(timeUs: number, snapped: boolean, event?: TimelineEvent): void {
    const last = this.scrubbed;
    if (last && last.timeUs === timeUs && last.snapped === snapped && last.event === event) return;
    this.scrubbed = event ? { timeUs, snapped, event } : { timeUs, snapped };
    this.out.reports.push(event ? { kind: 'scrub', timeUs, snapped, event } : { kind: 'scrub', timeUs, snapped });
  }

  private endScrub(): void {
    if (this.scrubbed) this.out.reports.push({ kind: 'scrub-end' });
    this.scrubbed = null;
  }

  /** Ends the session at `timeUs`: go live when it is within the live snap distance of now, commit it otherwise. */
  private end(timeUs: number, ctx: GestureContext, event?: TimelineEvent, tap = false): void {
    const view = this.current(ctx);
    this.endScrub();
    if (shouldSnapToLive(timeUs, ctx.nowUs, view.spanUs, view.widthPx)) {
      this.setView(liveView(view, ctx.nowUs));
      this.out.reports.push(tap ? { kind: 'live', tap } : { kind: 'live' });
    } else {
      this.setView(withPlayhead(view, timeUs));
      this.out.reports.push({ kind: 'commit', timeUs, ...(event ? { event } : {}), ...(tap ? { tap } : {}) });
    }
    this.phase = IDLE;
    this.origin = null;
    this.view = null;
  }

  private takeAway(ctx: GestureContext): void {
    const origin = this.origin ?? ctx.view;
    this.endScrub();
    if (origin !== this.current(ctx)) this.setView(origin);
    this.out.reports.push({ kind: 'cancel' });
    this.phase = IDLE;
    this.origin = null;
    this.view = null;
  }
}
