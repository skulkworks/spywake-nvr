// The camera screen's performance figures as lines of words: what the live picture plays and how well, the same figures
// a grid tile shows (`readout.ts`), and how long the picture is held for its boxes, or for a slow connection. Plain TypeScript, tested without a
// browser; CameraReadout.svelte draws them.
import { LINE_HOLD } from '../lib/sw/live-hold';
import type { ViewFigures } from './readout';

/** The live hold for boxes, in µs, as the view reports it (`LiveStats.boxHold`). */
export type Hold = { readonly us: number; readonly targetUs: number; readonly neededUs: number; readonly capUs: number; readonly lineUs?: number | null };

export type ReadoutPart = { readonly text: string; /** Out of the ordinary: drawn in amber. */ readonly warn?: boolean };
export type ReadoutLine = readonly ReadoutPart[];

const ms = (us: number) => Math.round(us / 1_000);

/** The panel's lines, in the Mac app's order: size, stream and codec; rates; late and dropped; the hold, while pictures are held. */
export function cameraReadoutLines(figures: ViewFigures, hold: Hold): ReadoutLine[] {
  const lines: ReadoutLine[] = [
    [{ text: figures.exact }, { text: figures.profile === 'main' ? 'Main' : 'Sub', warn: figures.fallback }, { text: figures.codec }],
    [{ text: figures.fps }, { text: figures.mbps }],
    [{ text: figures.late, warn: figures.lateWarn }, { text: figures.dropped, warn: figures.droppedWarn }],
  ];
  if (hold.lineUs != null) {
    lines.push([{ text: `Held ${ms(hold.us)} ms for the connection` }, { text: `needs ${ms(hold.lineUs)}` }, { text: `limit ${ms(LINE_HOLD.cap)}` }]);
    return lines;
  }
  // Boxes off or "Picture soonest" hold nothing, though the server's boxes would still need a hold.
  if (hold.neededUs > 0 && (hold.targetUs > 0 || hold.us > 0)) {
    lines.push([
      { text: `Held ${ms(hold.us)} ms for boxes` },
      { text: `needs ${ms(hold.neededUs)}`, warn: hold.neededUs > hold.capUs },
      { text: `limit ${ms(hold.capUs)}` },
    ]);
  }
  return lines;
}

/** Whether two panels read the same, so an unchanged one is not drawn again. */
export function sameLines(a: readonly ReadoutLine[], b: readonly ReadoutLine[]): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}
