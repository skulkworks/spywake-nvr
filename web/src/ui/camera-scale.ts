// A camera's timeline: where it is, and at which scale ("Your scale"). The scale a person sets by
// hand is theirs, kept on this device for every camera. An event that opens and a cluster that is clicked are visits:
// the timeline fits them, and goes back to the person's own scale afterwards. The rules are the Mac app's
// (`CameraArchive.swift`), and so are their cases in the tests. Plain TypeScript, tested without a browser.
import {
  atWidth, followNow, goLive, pickedEventView, recordedAt, released, startTimeline, visitSpanUs, zoomed, type DockTimeline, type PickedEvent, type Release, type RowBounds,
} from './camera-dock';
import { Glide, GLIDE_MS } from './timeline/glide';
import { SEC_US } from './timeline/units';
import { createTimelineView, type TimelineView } from './timeline/view';
import { clampSpanUs } from './timeline/zoom';

/** The picture an event opens on can be a little earlier than its start. */
const LEAD_US = 3 * SEC_US;

/** Why the timeline has a scale that is not the person's. An event is over by itself; a cluster lasts until they leave it. */
export type Visit =
  /** `endUs` null: still going on. */
  | { readonly kind: 'event'; readonly id: string; readonly startUs: number; readonly endUs: number | null }
  | { readonly kind: 'cluster' };

export type ScaleOptions = {
  readonly nowUs: number;
  /** The person's own span, as kept on this device. */
  readonly own: { read(): number; write(spanUs: number): void };
  /** Changes are shown at once: reduced motion, or nobody sees the track. */
  readonly still: () => boolean;
  /** Milliseconds, and the next frame to draw; the returned function calls it off. */
  readonly clock: { now(): number; frame(run: () => void): () => void };
  readonly changed: () => void;
};

/** An event of no length is on the timeline for a second, or it would be over as it opens. */
const endOf = (bounds: RowBounds) => (bounds.active || bounds.endUs === null ? null : Math.max(bounds.endUs, bounds.startUs + SEC_US));

export class CameraScale {
  private line: DockTimeline;
  private own: number;
  private visit: Visit | null = null;
  /** How far the track still has to move to its place, and the span it is drawn at on the way. */
  private slideUs = 0;
  private easedUs: number | null = null;
  private stopFrames: (() => void) | null = null;
  /** A zoom took over the span; the glide only finishes the place. */
  private spanTaken = false;
  /** The person's span changed under a hand and isn't written yet. */
  private unwritten = false;
  /** As a hand took hold of the track, or as something else changed it since: a gesture that is taken away puts it back. */
  private held: {
    readonly line: DockTimeline; readonly own: number; readonly visit: Visit | null; readonly slideUs: number; readonly easedUs: number | null; readonly unwritten: boolean;
  } | null = null;
  /** As drawn before the hand's last move: what a tap glides from. */
  private before: TimelineView;
  private shown: TimelineView;

  constructor(private readonly options: ScaleOptions) {
    this.own = options.own.read();
    this.line = startTimeline(options.nowUs, 1, this.own);
    this.before = this.shown = this.line.view;
  }

  /** Where the timeline is, or is on its way to. */
  get timeline(): DockTimeline { return this.line; }
  /** The track as drawn. */
  get drawn(): TimelineView { return this.shown; }
  get ownSpanUs(): number { return this.own; }
  get at(): Visit | null { return this.visit; }
  /** There is a scale of the person's to go back to. */
  get visiting(): boolean { return this.visit !== null && this.line.view.spanUs !== this.own; }
  get inCluster(): boolean { return this.visit?.kind === 'cluster' && this.visiting; }

  /** Live, the timeline follows now. */
  follow(nowUs: number): void { this.put(followNow(this.line, nowUs)); }

  width(widthPx: number): void { this.put(atWidth(this.line, widthPx)); }

  /** The time of the picture on screen, or one jumped to. Off the event it visits, the timeline goes back. */
  moveTo(timeUs: number): void {
    this.leaveEvent(timeUs);
    this.put(recordedAt(this.line, timeUs));
  }

  /** An event opened: the timeline fits it for as long as it plays. */
  open(id: string, event: PickedEvent, nowUs: number, oldestUs: number | null): void {
    const from = this.shown;
    this.visit = { kind: 'event', id, startUs: Math.min(event.rowStartUs ?? event.startUs, event.startUs), endUs: endOf(event) };
    this.line = pickedEventView(this.line, event, nowUs, oldestUs);
    this.glide(from);
  }

  /** What is known of the open event changed: it ended, or it turned out to be one of a row. The view widens to it, and never narrows. */
  bounds(id: string, row: RowBounds, nowUs: number): void {
    if (this.visit?.kind !== 'event' || this.visit.id !== id) return;
    const endUs = endOf(row);
    if (this.visit.startUs === row.startUs && this.visit.endUs === endUs) return;
    this.visit = { ...this.visit, startUs: row.startUs, endUs };
    const { view } = this.line, from = this.shown;
    this.line = { ...this.line, view: createTimelineView({ ...view, spanUs: Math.max(view.spanUs, visitSpanUs(view.playheadUs, row, nowUs)) }) };
    this.glide(from);
    this.leaveEvent(view.playheadUs);
  }

  /** A cluster clicked: into it, at the scale `view` has. */
  openCluster(view: TimelineView): void {
    const from = this.shown;
    this.visit = { kind: 'cluster' };
    this.line = { live: false, view };
    this.glide(from);
  }

  /** Playing came to where nothing is recorded before `untilUs` (null: nothing at all). An event that ends by then is over. */
  ranOut(untilUs: number | null): void {
    if (this.visit?.kind === 'event' && (untilUs === null || (this.visit.endUs !== null && untilUs >= this.visit.endUs))) this.endVisit();
  }

  /** Back to the person's own scale, with the playhead where it is. */
  endVisit(from: TimelineView = this.shown): void {
    this.visit = null;
    this.line = { ...this.line, view: createTimelineView({ ...this.line.view, spanUs: this.own }) };
    this.glide(from);
  }

  goLive(nowUs: number): void {
    const from = this.shown;
    this.line = goLive(this.line, nowUs);
    this.endVisit(from);
  }

  /** A zoom by hand: the scale is the person's own from now on, and kept: once the hand lets go, in a gesture. Nothing goes back, and nothing moves by itself. */
  zoom(spanUs: number, nowUs: number): void {
    this.own = clampSpanUs(spanUs);
    this.visit = null;
    if (this.held) this.unwritten = true;
    else this.options.own.write(this.own);
    this.line = zoomed(this.line, this.own, nowUs);
    this.easedUs = null;
    this.spanTaken = this.stopFrames !== null;
    this.draw();
  }

  /** A hand on the track: it stands still under it, drawn as it was. */
  grab(): void {
    if (this.held) return;
    this.stop();
    this.hold();
    this.before = this.shown;
  }

  /** The gesture was taken away: all is as the hand found it. It lets go after this. */
  cancel(): void {
    if (!this.held) return;
    const { widthPx } = this.line.view;
    const { line, own, visit, slideUs, easedUs, unwritten } = this.held;
    this.line = atWidth(line, widthPx);
    this.own = own;
    this.visit = visit;
    this.slideUs = slideUs;
    this.easedUs = easedUs;
    this.unwritten = unwritten;
    this.draw();
  }

  /** The hand let go: the scale goes where it was going. */
  letGo(): void {
    if (!this.held) return;
    this.held = null;
    if (this.unwritten) this.options.own.write(this.own);
    this.unwritten = false;
    this.glide(this.shown);
  }

  /** What a gesture on the track did to the view: another scale is a zoom by hand, another place moves the playhead. */
  hand(view: TimelineView): void {
    if (view.spanUs !== this.shown.spanUs) {
      // Live too, the playhead stays where the gesture has it: another view would end the gesture.
      this.zoom(view.spanUs, this.line.view.playheadUs);
    } else if (view.playheadUs !== this.shown.playheadUs) {
      if (!this.held) this.stop();
      this.before = this.shown;
      this.easedUs = view.spanUs === this.line.view.spanUs ? null : view.spanUs;
      this.slideUs = 0;
      this.line = { ...this.line, view: createTimelineView({ ...this.line.view, playheadUs: view.playheadUs }) };
      this.draw();
    }
  }

  /**
   * A gesture on the track ended. True when it went live. A tap (`tap`: a click beside the events) moves there, and is
   * the way back from a visit.
   */
  release(release: Release, nowUs: number, tap: boolean): boolean {
    const from = tap ? this.before : this.shown;
    this.line = { live: released({ live: this.line.live, view: this.shown }, release, nowUs).live, view: this.line.view };
    if (this.line.live) {
      this.line = goLive(this.line, nowUs);
      this.endVisit(from);
      return true;
    }
    if (release.kind === 'commit') this.line = recordedAt(this.line, release.timeUs);
    if (tap) this.endVisit(from);
    else {
      this.draw();
      this.leaveEvent(this.line.view.playheadUs);
      // What is committed stays, whatever the same hand does next.
      if (this.held) this.hold();
    }
    return false;
  }

  dispose(): void { this.stopFrames?.(); }

  private hold(): void {
    this.held = { line: this.line, own: this.own, visit: this.visit, slideUs: this.slideUs, easedUs: this.easedUs, unwritten: this.unwritten };
  }

  private leaveEvent(timeUs: number): void {
    if (this.visit?.kind !== 'event') return;
    const { startUs, endUs } = this.visit;
    if (timeUs < startUs - LEAD_US || (endUs !== null && timeUs >= endUs)) this.endVisit();
  }

  private put(line: DockTimeline): void {
    if (line === this.line) return;
    this.line = line;
    this.draw();
  }

  /** Eases from `from` to where the timeline is. Under a hand it waits, drawn as it was, until the hand lets go. */
  private glide(from: TimelineView): void {
    this.stop();
    const path = new Glide(from, this.line.view);
    if (this.held) {
      this.slideUs = from.playheadUs - this.line.view.playheadUs;
      this.easedUs = from.spanUs === this.line.view.spanUs ? null : from.spanUs;
      this.hold();
      this.draw();
      return;
    }
    this.slideUs = 0;
    this.easedUs = null;
    if (path.moves && !this.options.still()) {
      const startMs = this.options.clock.now();
      const step = () => {
        const ms = this.options.clock.now() - startMs;
        const over = ms >= GLIDE_MS;
        this.slideUs = path.offsetAt(ms);
        if (!this.spanTaken) this.easedUs = over ? null : path.spanAt(ms);
        this.stopFrames = over ? null : this.options.clock.frame(step);
        this.draw();
      };
      step();
      return;
    }
    this.draw();
  }

  private stop(): void {
    this.stopFrames?.();
    this.stopFrames = null;
    this.spanTaken = false;
  }

  private draw(): void {
    const { view } = this.line;
    this.show(this.slideUs === 0 && this.easedUs === null ? view
      : createTimelineView({ ...view, playheadUs: view.playheadUs + this.slideUs, spanUs: this.easedUs ?? view.spanUs }));
  }

  private show(view: TimelineView): void {
    this.shown = view;
    this.options.changed();
  }
}
