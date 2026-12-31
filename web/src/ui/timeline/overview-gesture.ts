// Pointer gestures on the all-cameras timeline's rows: a press that moves past the slop pans, two fingers pinch to
// zoom around their midpoint, and a press that never moved is a click. Plain TypeScript with no Svelte or DOM: the
// sheet passes each pointer event's id, position on the canvas and kind.
import { OVERVIEW_DRAG_SLOP_PX, panOverview, zoomOverview, type OverviewRange, type OverviewView } from './overview';
import { zoomSpanByPinch } from './zoom';

export type OverviewPointer = { readonly id: number; readonly x: number; readonly y: number; readonly kind: 'mouse' | 'touch' };

export type OverviewGestureHost = {
  view(): OverviewView;
  setView(view: OverviewView): void;
  nowUs(): number;
  widthPx(): number;
  /** The range drawn, which a pinch zooms around. */
  shownRange(): OverviewRange;
};

/**
 * One pointer down on the rows: where it is now (`x`, `y`), kept apart from where its pan starts from (`fromX`, `fromY`
 * and `view`), so a pinch that starts after a pan starts from where the fingers are.
 */
type Press = { x: number; y: number; fromX: number; fromY: number; view: OverviewView; moved: boolean; scrubbing: boolean; kind: 'mouse' | 'touch' };

export class OverviewGesture {
  private readonly host: OverviewGestureHost;
  private readonly presses = new Map<number, Press>();
  /** The two fingers pinching; a third finger joins the presses but not the pair. */
  private pinch: { a: number; b: number; distance: number; spanUs: number; midX: number } | null = null;

  constructor(host: OverviewGestureHost) {
    this.host = host;
  }

  /** A pointer is down on the rows. */
  get pressed(): boolean {
    return this.presses.size > 0;
  }

  down(pointer: OverviewPointer, scrubbing = false): void {
    const moved = this.presses.size > 0;
    this.presses.set(pointer.id, { x: pointer.x, y: pointer.y, fromX: pointer.x, fromY: pointer.y, view: this.host.view(), moved, scrubbing: scrubbing && !moved, kind: pointer.kind });
    if (!moved) return;
    // A second finger: no press is a click any more, and a pinch starts unless one is on.
    for (const each of this.presses.values()) {
      each.moved = true;
      each.scrubbing = false;
    }
    if (!this.pinch) this.startPinch();
  }

  /** Reports whether the move zoomed, panned, scrubbed, hovered, or stayed inside the drag threshold. */
  move(pointer: OverviewPointer): 'pinch' | 'pan' | 'scrub' | 'still' | 'hover' {
    const press = this.presses.get(pointer.id);
    if (!press) return 'hover';
    press.x = pointer.x;
    press.y = pointer.y;
    const widthPx = this.host.widthPx();
    const nowUs = this.host.nowUs();
    const pinch = this.pinch;
    if (pinch) {
      if (pointer.id !== pinch.a && pointer.id !== pinch.b) return 'still';
      const a = this.presses.get(pinch.a)!;
      const b = this.presses.get(pinch.b)!;
      const spanUs = zoomSpanByPinch(pinch.spanUs, pinch.distance, Math.hypot(a.x - b.x, a.y - b.y));
      const shown = this.host.shownRange();
      const fraction = pinch.midX / widthPx;
      this.host.setView(zoomOverview(this.host.view(), spanUs, nowUs, { timeUs: shown.startUs + fraction * (shown.endUs - shown.startUs), fraction }));
      return 'pinch';
    }
    const dx = pointer.x - press.fromX;
    const slop = OVERVIEW_DRAG_SLOP_PX[press.kind];
    if (!press.moved && Math.abs(dx) < slop && Math.abs(pointer.y - press.fromY) < slop) return 'still';
    press.moved = true;
    if (press.scrubbing) return 'scrub';
    this.host.setView(panOverview(press.view, -(dx / widthPx) * press.view.spanUs, nowUs));
    return 'pan';
  }

  /** A release that selects a time: a complete scrub or a press that never moved. */
  up(id: number, cancelled = false): boolean {
    const press = this.presses.get(id);
    this.presses.delete(id);
    if (this.pinch && (id === this.pinch.a || id === this.pinch.b)) {
      this.pinch = null;
      // The fingers left go on from the zoomed view and from where they are now, so lifting one never undoes the
      // zoom: two or more pinch again, one pans.
      const view = this.host.view();
      for (const each of this.presses.values()) {
        each.view = view;
        each.fromX = each.x;
        each.fromY = each.y;
      }
      if (this.presses.size >= 2) this.startPinch();
    }
    return !!press && (press.scrubbing || !press.moved) && !cancelled;
  }

  /** A pinch of the first two presses, from where they are now. */
  private startPinch(): void {
    const [[a, pa], [b, pb]] = [...this.presses.entries()];
    this.pinch = { a, b, distance: Math.hypot(pa.x - pb.x, pa.y - pb.y), spanUs: this.host.view().spanUs, midX: (pa.x + pb.x) / 2 };
  }
}
