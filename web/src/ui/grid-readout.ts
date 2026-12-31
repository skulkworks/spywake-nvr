// The grid's performance readout, switched on with I or its button in the top bar: for every tile playing, what it
// plays and how well, and for the grid the totals, beside Live in the top bar. Plain TypeScript, tested without a browser.
//
// It costs nothing while off: no timer, no frame callback, no message to the media worker, no element in any tile.
// While on, one timer for the whole grid reads, once a second, the stats each tile's view already has (the media
// worker sends them every 100 ms whether anyone reads them or not); it stops while the tab is hidden, behind the
// signed-out sheet and off the grid, and publishes only when a figure shown has changed.
import type { Readable } from 'svelte/store';
import type { TilePictureReadout } from './grid-pictures';
import { formatFps, formatMbps, formatTotals, totals, ViewReadout, workShare, WINDOW_MS, type Totals, type ViewFigures, type WorkReading } from './readout';

/** How often the readout reads the stats. */
export const READOUT_INTERVAL_MS = 1_000;

/** Where the choice is kept for this device: "1" on, anything else off. */
export const READOUT_STORAGE_KEY = 'sw.grid.readout';

type ChoiceStorage = Pick<Storage, 'getItem' | 'setItem'>;

/**
 * On or off, kept for this device. The stored choice is read once, the first time it is asked for; after that the
 * switch keeps its own value, so if storage cannot be read or written it still works for the visit, and says nothing.
 * A store too: the top bar, the screens and Settings each follow it, whichever of them switched it.
 */
export class ReadoutSwitch implements Readable<boolean> {
  private value?: boolean;
  private readonly followers = new Set<(on: boolean) => void>();

  constructor(private readonly storage: () => ChoiceStorage | undefined) {}

  get on(): boolean {
    if (this.value === undefined) {
      try { this.value = this.storage()?.getItem(READOUT_STORAGE_KEY) === '1'; }
      catch { this.value = false; }
    }
    return this.value;
  }

  subscribe(run: (on: boolean) => void): () => void {
    this.followers.add(run);
    run(this.on);
    return () => { this.followers.delete(run); };
  }

  set(on: boolean) {
    this.value = on;
    for (const run of [...this.followers]) run(on);
    try { this.storage()?.setItem(READOUT_STORAGE_KEY, on ? '1' : '0'); }
    catch { /* Kept for this visit only. */ }
  }
}

/** The page's switch: one per page, read the first time a grid asks. */
export const readoutSwitch = new ReadoutSwitch(() => localStorage);

/** What the readout reads: the grid's live pictures. */
export type ReadoutSource = {
  readout(): Record<string, TilePictureReadout>;
  /** Null while no view is open: the page's running total cannot be read then, and is not taken as zero. */
  readonly pageWorkMs: number | null;
};

/** Runs `run` every `ms` until the returned function is called. */
export type Every = (ms: number, run: () => void) => () => void;

let intervals = 0;
/** The page's timers for the readout, counted (in the test build) so a test can see that none runs while it is off. */
export const readoutInterval: Every = (ms, run) => {
  const timer = setInterval(run, ms);
  if (__SW_TEST_HOOKS__) intervals++;
  return () => {
    clearInterval(timer);
    if (__SW_TEST_HOOKS__) intervals--;
  };
};
/** How many of the readout's timers are running on the page now. */
export const readoutIntervals = () => intervals;

export type GridTotals = Totals & {
  /** The page's share of its time spent passing messages to and from the media worker, 0 to 1; null if unknown. */
  readonly page: number | null;
  /** The rates shown after how many are playing: "80 fps · 25 Mbit/s". */
  readonly rates: string;
  /** Everything in one line, the page's share too, for the line's tooltip. */
  readonly text: string;
};

export type GridFigures = {
  /** The figures of each tile playing, by camera ID; a tile not here shows none. */
  readonly tiles: ReadonlyMap<string, ViewFigures>;
  readonly totals: GridTotals;
};

export type GridReadoutOptions = {
  every: Every;
  /** The page's clock, in milliseconds (the clock `pageWorkMs` is measured on). */
  now(): number;
  /**
   * Whether the tile's state says its camera is live. A tile whose camera is off, offline, stalled or connecting
   * shows no figures, only what its state already says, whatever its view last drew.
   */
  live(id: string): boolean;
  /** Told the figures when a figure shown changes, and null when the readout stops. */
  publish(figures: GridFigures | null): void;
};

/**
 * Whether a tile is playing, as far as its view says: started, in view and not paused, its first picture drawn, and
 * a picture size known (a view that has drawn).
 */
export function playing(tile: TilePictureReadout): boolean {
  return tile.started && tile.inView && !tile.paused && tile.pictured && tile.stats !== null && tile.stats.height > 0;
}

/** The grid's readout. `run` with the grid's pictures starts it; `run(null)` stops it and drops what it held. */
export class GridReadout {
  private source: ReadoutSource | null = null;
  private stop?: () => void;
  private readonly views = new Map<string, { view: number; readout: ViewReadout }>();
  private work: WorkReading[] = [];
  private last: GridFigures | null = null;
  /** Readings taken since the page opened, for tests. */
  ticks = 0;

  constructor(private readonly options: GridReadoutOptions) {}

  get running() { return this.stop !== undefined; }

  /** Reads `source` from now on, at once and then once a second; null stops the timer and publishes null. */
  run(source: ReadoutSource | null) {
    if (source === this.source) return;
    this.halt();
    this.source = source;
    if (!source) return;
    this.tick();
    this.stop = this.options.every(READOUT_INTERVAL_MS, () => this.tick());
  }

  private halt() {
    this.stop?.();
    this.stop = undefined;
    this.source = null;
    this.views.clear();
    this.work = [];
    if (this.last !== null) {
      this.last = null;
      this.options.publish(null);
    }
  }

  private tick() {
    const source = this.source;
    if (!source) return;
    if (__SW_TEST_HOOKS__) this.ticks++;
    const tiles = new Map<string, ViewFigures>();
    let changed = this.last === null;
    const cameras = source.readout();
    for (const [id, tile] of Object.entries(cameras)) {
      if (!tile.stats || !playing(tile) || !this.options.live(id)) {
        this.views.delete(id);
        continue;
      }
      let view = this.views.get(id);
      if (!view || view.view !== tile.view) this.views.set(id, view = { view: tile.view, readout: new ViewReadout() });
      const figures = view.readout.read(tile.stats, this.options.now());
      tiles.set(id, figures);
      if (this.last?.tiles.get(id) !== figures) changed = true;
    }
    for (const id of this.views.keys()) if (!(id in cameras)) this.views.delete(id);
    if (this.last && this.last.tiles.size !== tiles.size) changed = true;

    // No reading while no view is open: the share starts again from two readings taken with one open.
    const workMs = source.pageWorkMs;
    let page: number | null = null;
    if (workMs === null) this.work = [];
    else {
      const now: WorkReading = { pageMs: this.options.now(), workMs };
      const newest = this.work.at(-1);
      if (newest && now.workMs < newest.workMs) this.work = [];
      this.work.push(now);
      while (this.work.length > 1 && now.pageMs - this.work[0].pageMs > WINDOW_MS) this.work.shift();
      page = workShare(this.work.length > 1 ? this.work[0] : null, now);
    }
    const total = totals([...tiles.values()]);
    const text = formatTotals(total, page);
    const previous = this.last?.totals;
    const sameTotals = previous && previous.text === text && previous.playing === total.playing && previous.fps === total.fps && previous.mbps === total.mbps;
    if (!changed && sameTotals) return;
    this.last = {
      tiles: changed ? tiles : this.last!.tiles,
      totals: sameTotals ? previous : { ...total, page: page === null ? null : Math.round(page * 10_000) / 10_000, rates: `${formatFps(total.fps)} · ${formatMbps(total.mbps)}`, text },
    };
    this.options.publish(this.last);
  }

  dispose() { this.halt(); }
}
