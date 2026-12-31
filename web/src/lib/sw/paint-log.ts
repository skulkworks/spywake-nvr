// The recorded lane's paint log, for the browser specs only (parked replay): every paint of a recorded picture, as it
// was made, kept per engine until the media worker sends it with the next status (`PlaybackStatus.paints`), then on
// the page (`swRecordedPaints`) until a spec takes it. Every use sits under `if (__SW_TEST_HOOKS__)` (or
// `__SW_TEST_HOOKS__ ?`), so the shipped build drops this module whole (`tests/probe-scan.ts`
// checks both builds).
import type { Paint } from './playback';

/**
 * Box entries kept, on the worker for each engine and on the page: a paint is one, and one more for each box on it.
 * When there would be more, the oldest paints go and are counted, so a spec can tell its evidence is incomplete.
 */
export const PAINT_ENTRIES = 250_000;

/** Paints kept, their box entries, and how many paints were let go to keep within `PAINT_ENTRIES`. */
export type KeptPaints = { paints: Paint[]; entries: number; dropped: number };

const entriesOf = (paint: Paint) => 1 + paint.boxes.length;

let logs: WeakMap<object, KeptPaints> | undefined;
/** Each engine's last paint, for a copy of its canvas drawn again (`logAgain`). */
let last: WeakMap<object, Paint> | undefined;

export const PAINT_LOG = {
  /** An empty log. */
  kept: (): KeptPaints => ({ paints: [], entries: 0, dropped: 0 }),
  /** Adds `paints` to `log`, and `dropped` to its count, letting the oldest go past `PAINT_ENTRIES`. */
  keep(log: KeptPaints, paints: readonly Paint[], dropped: number) {
    log.dropped += dropped;
    for (const paint of paints) {
      log.paints.push(paint);
      log.entries += entriesOf(paint);
    }
    let gone = 0;
    while (log.entries > PAINT_ENTRIES && gone < log.paints.length) log.entries -= entriesOf(log.paints[gone++]);
    if (gone) {
      log.paints.splice(0, gone);
      log.dropped += gone;
    }
  },
  /** Keeps a paint of `owner`'s canvas. */
  logPaint(owner: object, paint: Paint) {
    logs ??= new WeakMap();
    let log = logs.get(owner);
    if (!log) logs.set(owner, log = PAINT_LOG.kept());
    PAINT_LOG.keep(log, [paint], 0);
    (last ??= new WeakMap()).set(owner, paint);
  },
  /** The last paint of `owner`'s canvas drawn again as it was (its bitmap scaled to a new size). */
  logAgain(owner: object) {
    const paint = last?.get(owner);
    if (paint) PAINT_LOG.logPaint(owner, paint);
  },
  /** The paints of `owner`'s canvas since this was last called, and how many of them were let go. */
  takePaints(owner: object): { paints: Paint[]; dropped: number } {
    const log = logs?.get(owner);
    logs?.delete(owner);
    return { paints: log?.paints ?? [], dropped: log?.dropped ?? 0 };
  },
};
