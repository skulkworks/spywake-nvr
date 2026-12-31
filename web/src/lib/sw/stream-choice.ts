import type { Profile } from './api';

/**
 * A size in device pixels; `ratio`, when known, is how many device pixels a CSS pixel is (the boxes' sizes are in CSS
 * pixels).
 */
/**
 * A canvas's size in device pixels (rounded, its backing store), the device pixel ratio, and its size in CSS px as
 * measured (unrounded): boxes take their tier and label rule from the measured size.
 */
export type DeviceSize = { width: number; height: number; ratio?: number; css?: CssSize };
export type CssSize = { width: number; height: number };
export type SelectionReason = 'size' | 'codec' | 'decoder-pressure' | 'application' | 'line';
type Options = {
  display: DeviceSize;
  sub?: DeviceSize;
  subAvailable: boolean;
  mainAvailable: boolean;
  requested?: Profile;
  pressure: boolean;
  /** The line doesn't carry the grid's main streams (`LinePressure`). */
  line?: boolean;
};

export function chooseStream(options: Options): { profile: Profile | null; reason: SelectionReason } {
  const { display, sub, subAvailable, mainAvailable, requested, pressure, line } = options;
  const covers = sub && sub.width >= display.width && sub.height >= display.height;
  const preferred = requested ?? (covers ? 'sub' : 'main');
  if (preferred === 'main' && !mainAvailable && subAvailable) return { profile: 'sub', reason: 'codec' };
  if (preferred === 'sub' && !subAvailable && mainAvailable) return { profile: 'main', reason: 'codec' };
  if (!mainAvailable && !subAvailable) return { profile: null, reason: 'codec' };
  if (preferred === 'main' && line && subAvailable) return { profile: 'sub', reason: 'line' };
  if (preferred === 'main' && pressure && subAvailable) return { profile: 'sub', reason: 'decoder-pressure' };
  return { profile: preferred, reason: requested ? 'application' : 'size' };
}

/**
 * How a grid finds that the line can't carry its main streams, in seconds. The apps have the same numbers (`GridLinePressure`),
 * and both are held to `shared-fixtures/grid-line.json`.
 */
export const LINE = {
  /** How often the tiles' pictures are counted. */
  sample: 2,
  /** A tile is short of pictures below this share of what its camera sends. */
  share: 0.75,
  /**
   * What the share is taken over: the longest time between two whole pictures of the cameras, within these bounds. A whole
   * picture holds up what follows, which then comes in a rush: over that time it adds up on a line that is well.
   */
  leastSpan: 4,
  mostSpan: 10,
  /**
   * Short for so much longer than the span on every connection at once, and the line doesn't carry it. It is looked for in the
   * last twice as long. Pictures lost once stay in the share for the length of the span, and are no reason yet.
   */
  beyond: 6,
  /**
   * The same for a grid whose cameras are all on one connection. After a few lost packets one connection alone can crawl for a
   * quarter of a minute on a line with room to spare (140 ms, 0.2% lost), and there is no other beside it to tell the line by.
   */
  alone: 20,
  /** The first wait before main is tried again. It doubles each time that fails, up to the longest. */
  retry: 60,
  longest: 3600,
  /** Main that held this long didn't fail: the next wait is the first again. */
  held: 600,
  /** A stream isn't counted for so long after its first live picture: it starts with every picture since its last key. */
  settling: 5,
  /** With nothing playing for so long (another page, another app, asleep, no connection), the line is a new one, and main is tried at once. */
  away: 20,
} as const;

/** One tile over one sample, by its camera and stream: whether it would show main by its size, the live connection it is on, and the share of its camera's pictures that arrived. */
export type LineTile = { readonly id: string; readonly main: boolean; readonly connection: number; readonly share: number };

/** The connections these tiles' main streams come on. One on which nothing comes at all has broken, or the whole line has: small streams would help neither. */
const connectionsOf = (tiles: readonly LineTile[]) => [...new Set(tiles.filter(({ main, share }) => main && share > 0).map(({ connection }) => connection))];

/**
 * Whether these tiles fall short together. One camera alone says nothing about the line, and neither do connections that stop
 * while another goes on: each recovers from its own losses, but they share what the line carries.
 */
function fallsShort(tiles: readonly LineTile[]) {
  const short = tiles.filter(({ share }) => share < LINE.share), mains = tiles.filter(({ main }) => main);
  // More than half: where as many come whole beside them on the same connection, it is the cameras.
  const most = (list: readonly LineTile[]) => list.filter(({ share }) => share < LINE.share).length * 2 > list.length;
  if (short.length < 2 || !most(mains)) return false;
  const connections = connectionsOf(tiles);
  return connections.length > 0 && connections.every((number) => most(mains.filter(({ connection }) => connection === number)));
}

/**
 * Whether the line carries a grid's main streams, told by what arrives on all its tiles together, over all the connections
 * they are spread over (`LiveSpread`).
 */
export class LinePressure {
  limited = false;
  /** The newest counts, as many as the span takes. */
  private counts: { seconds: number; tiles: ReadonlyMap<string, LineTile> }[] = [];
  private verdicts: { at: number; seconds: number; short: boolean; several: boolean; uneven: ReadonlySet<string> }[] = [];
  private wait: number = LINE.retry;
  private steppedAt = -Infinity;
  private triedAt = -Infinity;
  /** When it last played. */
  private seenAt?: number;

  /**
   * Called as time goes by, and before a grid opens: what was learned about the line ends once nothing has played for a while,
   * or when the clock was set. True when `limited` has changed. `now` goes on while the computer sleeps.
   */
  back(now: number, playing = true): boolean {
    const gap = now - (this.seenAt ??= now);
    if (playing) this.seenAt = now;
    if (gap > -1 && gap < LINE.away) return false;
    const { limited } = this;
    this.reset();
    this.seenAt = now;
    return limited;
  }

  /** A tile's pictures have lately come unevenly, by themselves or with the whole grid's: late ones say nothing about the decoder. */
  troubled(id: string) {
    const last = this.verdicts.at(-1)?.at ?? 0;
    return this.verdicts.some(({ at, uneven }) => last - at < 2 * LINE.mostSpan && uneven.has(id));
  }

  /**
   * Times in seconds, `keys` the longest between two whole pictures of the cameras. True when `limited` has changed: every tile
   * then changes its stream together. `spread`: whether the cameras are on as many connections as a grid that opens with main
   * gets (`LiveSpread`).
   */
  observe(now: number, seconds: number, keys: number, tiles: readonly LineTile[], spread = true): boolean {
    if (this.back(now)) return true;
    // In whole samples.
    const span = Math.min(LINE.mostSpan, Math.max(LINE.leastSpan, Math.ceil(keys / LINE.sample) * LINE.sample));
    const needed = span + LINE.beyond, alone = span + LINE.alone;
    if (now - (this.verdicts.at(-1)?.at ?? now) > LINE.mostSpan) this.verdicts = [];
    // A break in the counting: what came before it adds up to nothing.
    if (!(seconds > 0 && seconds <= LINE.leastSpan) || !tiles.some(({ main }) => main)) {
      this.counts = [];
      // Small streams too slow to be counted can't say that the line is well. Main is tried a little later then.
      if (!this.limited || this.verdicts.some(({ short }) => short) || now - this.steppedAt < this.wait + needed) return false;
      return this.step(now, spread);
    }
    this.counts.push({ seconds, tiles: new Map(tiles.map((tile) => [tile.id, tile])) });
    const total = (list: readonly { seconds: number }[]) => list.reduce((sum, item) => sum + item.seconds, 0);
    while (total(this.counts) - this.counts[0].seconds >= span) this.counts.shift();
    /** Over the whole span, and only of tiles that were there for all of it, on the same connection. */
    const whole = total(this.counts) < span ? [] : tiles.flatMap((tile) => {
      const shares = this.counts.map((count) => {
        const then = count.tiles.get(tile.id);
        return then?.connection === tile.connection ? then.share * count.seconds : NaN;
      });
      const share = shares.reduce((sum, part) => sum + part, 0) / total(this.counts);
      return Number.isNaN(share) ? [] : [{ ...tile, share }];
    });
    const uneven = fallsShort(tiles) ? tiles : tiles.filter(({ share }) => share < LINE.share);
    this.verdicts.push({ at: now, seconds, short: fallsShort(whole), several: connectionsOf(whole).length > 1, uneven: new Set(uneven.map(({ id }) => id)) });
    while (total(this.verdicts) - this.verdicts[0].seconds >= alone * 2) this.verdicts.shift();
    let since = this.verdicts.length;
    for (let sum = 0; since > 0 && sum < needed * 2; sum += this.verdicts[since].seconds) since--;
    const lately = this.verdicts.slice(since);
    if (this.limited) {
      if (lately.some(({ short }) => short) || total(lately) < needed || now - this.steppedAt < this.wait) return false;
    } else if (total(lately.filter(({ short, several }) => short && several)) < needed && total(this.verdicts.filter(({ short }) => short)) < alone) return false;
    return this.step(now, spread);
  }

  private step(now: number, spread: boolean) {
    if (this.limited) this.triedAt = now;
    else {
      // On fewer connections than it should have had, it says little about the line, and the wait stays.
      if (now - this.triedAt >= LINE.held) this.wait = LINE.retry;
      else if (spread) this.wait = Math.min(LINE.longest, this.wait * 2);
      this.steppedAt = now;
    }
    this.limited = !this.limited;
    this.counts = [];
    this.verdicts = [];
    return true;
  }

  /** Another network, another line: nothing learned on the last one holds. */
  reset() {
    this.limited = false;
    this.counts = [];
    this.verdicts = [];
    this.wait = LINE.retry;
    this.steppedAt = this.triedAt = -Infinity;
  }
}

/**
 * Counts the pictures of one stream as they arrive, against the rate its camera sends them at: by when the server got them, as
 * a camera's own clock may be wrong, or run on at its daytime rate at night.
 */
export class Arrivals {
  private count = 0;
  /** When its first picture came, in seconds. */
  private since?: number;
  /** The rate is taken over 4 to 8 s: from the older of two marks to the last picture. */
  private marks?: [older: Mark, newer: Mark];
  private last?: Mark;
  /** Microseconds between two pictures, 0 while it isn't known. */
  private interval = 0;

  /** `now` in seconds, on the clock `take` is called with. */
  add(sequence: number, arrivalUs: number, now: number) {
    this.count++;
    this.since ??= now;
    const mark = { sequence, arrivalUs };
    if (!this.marks || !this.last || sequence <= this.last.sequence || arrivalUs < this.last.arrivalUs) this.marks = [mark, mark];
    else if (arrivalUs - this.marks[1].arrivalUs >= 4_000_000) this.marks = [this.marks[1], mark];
    this.last = mark;
    const [from] = this.marks, time = arrivalUs - from.arrivalUs;
    if (time >= 1_000_000) this.interval = time / (sequence - from.sequence);
  }

  /** It has just begun, with every picture since its last key at once: neither the line nor the decoder is judged by those. */
  settling(now: number) { return this.since === undefined || now - this.since < LINE.settling; }

  /** The share that arrived over `seconds`, and a new count. Null for a stream that has just begun, and for a camera whose rate isn't known, or too slow to tell in that time. */
  take(seconds: number, now: number): number | null {
    const { count, interval } = this;
    this.count = 0;
    if (this.settling(now) || !interval) return null;
    const expected = seconds * 1_000_000 / interval;
    return expected < 4 ? null : count / expected;
  }
}
type Mark = { sequence: number; arrivalUs: number };

export class DecoderPressure {
  private sample?: { now: number; frames: number; misses: number };
  private accumulated = 0;
  private recoveryMs = 15_000;
  private lastRecovery = -Infinity;
  /** Timestamp (ms) of the last queue- or byte-limit reset on main: two within 30 s step down. */
  private lastOverload = -Infinity;
  /** Pictures and late or dropped ones over the seconds being counted towards a change. */
  private window = { frames: 0, misses: 0 };
  limited = false;
  /**
   * The share (0 to 1) of pictures late or dropped over the seconds that last stepped the view down: what the camera
   * view says ("14% of pictures late"). Null when no picture was measured in them: there is no share to give, and
   * the view says the stream stopped sending pictures.
   */
  lateShare: number | null = 0;

  observe(now: number, frames: number, misses: number) {
    const last = this.sample;
    if (!last) { this.sample = { now, frames, misses }; return false; }
    const elapsed = now - last.now;
    if (elapsed < 1_000) return false;
    this.sample = { now, frames, misses };
    if (elapsed > 5_000) { this.restartWindow(); return false; }
    const count = frames - last.frames;
    const missed = misses - last.misses;
    const rate = count > 0 ? missed / count : 1;
    if (this.limited ? rate <= 0.005 : rate > 0.01) {
      this.accumulated += elapsed;
      this.window.frames += Math.max(0, count);
      this.window.misses += Math.max(0, missed);
    } else this.restartWindow();
    if (this.accumulated < (this.limited ? this.recoveryMs : 4_000)) return false;
    if (!this.limited) this.lateShare = this.window.frames > 0 ? Math.min(1, this.window.misses / this.window.frames) : null;
    this.restartWindow();
    if (this.limited) {
      this.lastRecovery = now;
      this.lastOverload = -Infinity;
    } else {
      this.lastOverload = -Infinity;
      if (now - this.lastRecovery < 30_000) this.recoveryMs = Math.min(120_000, this.recoveryMs * 2);
    }
    this.limited = !this.limited;
    return true;
  }

  /**
   * Records a queue- or byte-limit reset on main: two such resets within 30 s step down without needing an observation
   * window that survives a long keyframe gap between them.
   */
  overload(now: number) {
    if (this.limited) return false;
    const repeated = now - this.lastOverload <= 30_000;
    if (!repeated) {
      this.lastOverload = now;
      return false;
    }
    this.lastOverload = -Infinity;
    this.lateShare = this.window.frames > 0 ? Math.min(1, this.window.misses / this.window.frames) : null;
    this.restartWindow();
    if (now - this.lastRecovery < 30_000) this.recoveryMs = Math.min(120_000, this.recoveryMs * 2);
    this.limited = true;
    return true;
  }

  /**
   * Back to main now at the owner's asking (Try 4K again), as an automatic recovery at `now` would: a step down
   * again soon after waits longer before the next recovery.
   */
  retry(now: number) {
    if (!this.limited) return;
    this.limited = false;
    this.lastRecovery = now;
    this.lastOverload = -Infinity;
    this.restartWindow();
  }

  resetSample() { this.sample = undefined; this.restartWindow(); }

  /** Resets any automatic step-down (e.g. returning to live from recorded playback, fresh as opening the view). */
  reset() {
    this.limited = false;
    this.recoveryMs = 15_000;
    this.lastRecovery = -Infinity;
    this.lastOverload = -Infinity;
    this.lateShare = 0;
    this.resetSample();
  }

  private restartWindow() {
    this.accumulated = 0;
    this.window = { frames: 0, misses: 0 };
  }
}
