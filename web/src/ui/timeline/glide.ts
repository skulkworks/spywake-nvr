// How a camera's timeline moves when a click changes its place or its scale: one short ease for both together, around
// the playhead ("Your scale"; the Mac app's `TimelineGlide`). Plain functions of time.

/** The time under the playhead and the scale. */
export type Place = { readonly playheadUs: number; readonly spanUs: number };

export const GLIDE_MS = 300;

/**
 * From one place to another. The scale moves logarithmically, so it looks even, and the place in widths of the track,
 * so that where it goes never leaves the track on the way. A long way starts one track away, so it takes no longer.
 */
export class Glide {
  /** How far away the old place is, in widths of the track at the old scale. */
  private readonly widths: number;

  constructor(private readonly from: Place, private readonly to: Place) {
    const most = Math.max(from.spanUs, to.spanUs);
    this.widths = Math.min(most, Math.max(-most, from.playheadUs - to.playheadUs)) / from.spanUs;
  }

  get moves(): boolean {
    return this.widths !== 0 || this.from.spanUs !== this.to.spanUs;
  }

  spanAt(ms: number): number {
    return ms >= GLIDE_MS ? this.to.spanUs : this.from.spanUs * Math.pow(this.to.spanUs / this.from.spanUs, 1 - this.left(ms));
  }

  /** From the new place, in time. */
  offsetAt(ms: number): number {
    return Math.round(this.widths * this.left(ms) * this.spanAt(ms)) + 0;
  }

  private left(ms: number): number {
    return Math.pow(1 - Math.min(1, Math.max(0, ms) / GLIDE_MS), 3);
  }
}
