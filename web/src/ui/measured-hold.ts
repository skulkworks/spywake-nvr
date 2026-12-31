// The live picture's own measure of how long its boxes take, for the Boxes menu and Settings → This device.
import { writable, type Readable } from 'svelte/store';

const measured = writable<number | null>(null);

/** The hold the last camera view in this tab used, once measured from arrivals (null until one has). Kept in memory only. */
export const measuredHold: Readable<number | null> = { subscribe: measured.subscribe };

/**
 * A camera view's hold for boxes: what they need, capped by what the view can buffer (`capUs`), kept only when it was
 * measured from arrivals; Timing's estimate alone leaves the row at "about 0.2 s".
 */
export function noteHold(neededUs: number, capUs: number, measuredFromArrivals: boolean): void {
  if (measuredFromArrivals && neededUs > 0) measured.set(Math.min(neededUs, capUs));
}
