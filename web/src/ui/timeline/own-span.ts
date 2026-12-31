// The scale a person set on a camera's timeline by hand: one value for this device, used by every camera (
// "Your scale"). Plain TypeScript, tested without a browser.
import { clampSpanUs, DEFAULT_SPAN_US } from './zoom';

/** Where it is kept: the span in microseconds. */
export const OWN_SPAN_KEY = 'sw.timeline.span';

type SpanStorage = Pick<Storage, 'getItem' | 'setItem'>;

/**
 * Read from storage each time a camera opens, so what another tab set counts too. A stored value that is no span reads
 * as the default, and one outside the zoom's limits as the nearest limit. A span that could not be written is kept for
 * this visit to the page.
 */
export class OwnSpan {
  private unsaved: number | null = null;

  constructor(private readonly storage: () => SpanStorage | undefined) {}

  read(): number {
    if (this.unsaved !== null) return this.unsaved;
    try {
      const stored = Number(this.storage()?.getItem(OWN_SPAN_KEY) ?? NaN);
      return Number.isFinite(stored) && stored > 0 ? clampSpanUs(Math.round(stored)) : DEFAULT_SPAN_US;
    } catch {
      return DEFAULT_SPAN_US;
    }
  }

  write(spanUs: number): void {
    try {
      const storage = this.storage();
      if (!storage) throw new Error('no storage');
      storage.setItem(OWN_SPAN_KEY, String(Math.round(spanUs)));
      this.unsaved = null;
    } catch {
      this.unsaved = spanUs;
    }
  }
}

/** This page's: one for every camera it shows. */
export const ownSpan = new OwnSpan(() => (typeof localStorage === 'undefined' ? undefined : localStorage));
