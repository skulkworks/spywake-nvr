// The live hold: how far a live view's pictures are held back so its boxes sit on the picture. One per
// view, kept across the lanes that serve it (a switch of stream keeps it), in plain TypeScript so every rule is tested
// without a browser.
//
// - The hold a view needs is one detector period plus the analysis delay: Timing's delay at first, then the 95th
//   percentile of the lags observed (a Tracks record's arrival against its picture time). Each lane keeps its own
//   (`HoldNeed`, from its own Timing and records); the view's hold follows the lane on screen, and takes an incoming
//   lane's only when that lane takes over (`follow`), moving from where it is at the usual rate.
// - It is held only while the view draws boxes and the owner chose "Boxes exact"; otherwise the target is none.
// - The hold moves towards its target at 150 ms a second (the picture plays slightly slow or fast, never a jump), and
//   once it has reached a target it has seen enough lags for, follows later changes at 10 ms a second.
// - It starts from nothing whenever the view shows a picture at once (a view opening, resuming, or starting again
//   after a break in its pictures), so the first pictures are never stopped while the hold builds.
// - It never exceeds 0.4 s, nor what the view's share of decoded memory carries at the stream's picture size and rate
//   (`room`): a queued picture is never pushed out before it is due. Past either, and when samples stop coming, the view
//   says its boxes are behind (`behind`).

/** The largest hold: past it the view says "Boxes behind" rather than delay live further. */
export const HOLD_CAP_US = 400_000;
/** How fast the hold moves while rising or falling: 150 ms of hold a second. */
export const HOLD_RATE = 0.15;
/** How fast a settled hold follows the lag it observes: 10 ms a second. */
export const SETTLED_RATE = 0.01;
/** How long the hold a view needs must stay past the cap before the view says its boxes are behind. */
export const BEHIND_AFTER_US = 1_000_000;
/**
 * How long a tracked object can go without a sample and still be tracked: the tracker ends a lost track after a second
 * of misses, so samples late by less than the hold plus this are not counted as analysis falling behind.
 */
export const LOST_TRACK_US = 1_000_000;
/**
 * The most one record's lag counts for: a record later than this (a server stalled for a while) counts as this late,
 * so the boxes are behind, without one stall setting the hold for long after.
 */
const LAG_LIMIT_US = 10_000_000;
/** Lags kept for the percentile. */
const LAGS = 128;
/** How long a lag counts: with one look a second, 128 of them are over two minutes and say nothing about now. */
const LAG_WINDOW_US = 30_000_000;
/** Lags seen before a hold that has reached its target counts as settled. */
const SETTLE_LAGS = 4;

/** What one lane's boxes need held: its detector period and the lag of its Tracks records. */
export class HoldNeed {
  private period = 0;
  private seed = 0;
  private lag = 0;
  private middle = 0;
  private lags: { lag: number; at: number }[] = [];

  /** The lane's Timing: the detector period and the analysis delay (zero period: no analysis, nothing to hold for). */
  timing(periodUs: number, delayUs: number) {
    this.period = periodUs;
    this.seed = this.lag = this.middle = periodUs ? delayUs : 0;
    this.lags = [];
  }

  /**
   * How late one Tracks record came: its arrival against its picture time, on the server's clock. Only genuine records
   * (a lane keeps the seed after a reset key out), each counted however late it is, up to LAG_LIMIT_US,
   * for LAG_WINDOW_US from `now`.
   */
  observe(lagUs: number, now: number) {
    if (!this.period || lagUs < 0) return;
    this.lags = this.lags.filter(({ at }) => at > now - LAG_WINDOW_US);
    this.lags.push({ lag: Math.min(lagUs, LAG_LIMIT_US), at: now });
    if (this.lags.length > LAGS) this.lags.shift();
    const sorted = Float64Array.from(this.lags, ({ lag }) => lag).sort();
    this.lag = sorted[Math.ceil(sorted.length * 0.95) - 1] ?? this.seed;
    this.middle = sorted[Math.ceil(sorted.length / 2) - 1] ?? this.seed;
  }

  /** One period plus the lag, uncapped; none without analysis. */
  get needed() { return this.period ? this.period + this.lag : 0; }
  /**
   * What the boxes need most of the time. On a long line the few behind each large key picture come late, and so do the
   * pictures around them: the boxes aren't behind for that. The apps have the same rule.
   */
  get usual() { return this.period ? this.period + this.middle : 0; }
  /** Lags observed since the lane's Timing. */
  get observed() { return this.lags.length; }
}

export class LiveHold {
  private current = 0;
  private updated?: number;
  private need = new HoldNeed();
  private drawing = false;
  private holding = false;
  private settled = false;
  private overSince?: number;
  private roomUs = Infinity;
  /** Whether the view presents live pictures now: from a picture shown at once (`restart`) until `idle`. */
  private presenting = false;

  /**
   * Follows `need` from here, at `now`: the lane on screen (at its Timing), or one taking over. The hold moves from where
   * it is to the new target at the usual rate, never a jump; its second over the cap is checked again at once.
   */
  follow(need: HoldNeed, now: number) {
    this.need = need;
    this.settled = false;
    this.check(now);
  }

  /**
   * Marks when the need went past the cap, at `now`: the need of the lane on screen changed (a record, a Timing, a
   * takeover), the room changed, or a picture was presented. A need back under the cap between two reads of `behind`
   * starts its second again.
   */
  check(now: number) {
    if (this.drawing && this.presenting && this.need.usual > this.cap) this.overSince ??= now;
    else this.overSince = undefined;
  }

  /** The view stopped presenting live pictures (hidden, paused, or showing recorded footage): nothing to say, nothing counted. */
  idle() {
    this.presenting = false;
    this.overSince = undefined;
  }

  /** Whether the view draws boxes now, and whether it holds its pictures for them ("Boxes exact"). */
  set(drawing: boolean, holding: boolean) {
    holding &&= drawing;
    if (holding !== this.holding) this.settled = false;
    this.drawing = drawing;
    this.holding = holding;
    if (!drawing) this.overSince = undefined;
  }

  /**
   * The longest hold the view's decoded memory carries now (`holdRoomUs`). A hold above it drops to it at once: the
   * pictures it would wait for could not stay queued until they are due.
   */
  room(roomUs: number) {
    this.roomUs = Math.max(0, roomUs);
    this.current = Math.min(this.current, this.roomUs);
  }

  /** The view showed a picture at once: the hold starts again from nothing and rises, and its second over the cap too. */
  restart(now: number) {
    this.current = 0;
    this.updated = now;
    this.settled = false;
    this.presenting = true;
    this.overSince = undefined;
    this.check(now);
  }

  /** The hold the view's boxes need: one period plus the lag, uncapped; none without analysis. */
  get needed() { return this.need.needed; }
  /** Whether `needed` comes from lags observed since the lane's Timing, rather than Timing's own estimate. */
  get measured() { return this.need.observed > 0; }
  /** The most the view holds: 0.4 s, or less when its decoded memory carries less. */
  get cap() { return Math.min(HOLD_CAP_US, this.roomUs); }
  /** Where the hold is going: what boxes need, at most the cap, while the view holds for them; else none. */
  get target() { return this.holding ? Math.min(this.cap, this.needed) : 0; }
  /** The hold now. */
  get value() { return this.current; }

  /** The hold at `now` (µs, monotonic), moved towards its target since the last call. */
  advance(now: number) {
    const target = this.target;
    const elapsed = this.updated === undefined ? 0 : Math.max(0, now - this.updated);
    this.updated = now;
    const step = elapsed * (this.settled ? SETTLED_RATE : HOLD_RATE);
    this.current += Math.max(-step, Math.min(step, target - this.current));
    if (this.current === target && (!this.holding || this.need.observed >= SETTLE_LAGS)) this.settled = true;
    this.check(now);
    return this.current;
  }

  /**
   * How far behind the view's boxes are, or null when they are not: the hold they need most of the time, once it has been
   * past the cap (0.4 s, or what memory carries) for a second; or, given `lateUs` (how old the newest sample of the view's moving tracks is, on the
   * server's clock, or null with none), that age once it is past the hold and a lost track's second. Null while the
   * view draws no boxes or presents no live pictures.
   */
  behind(now: number, lateUs: number | null): number | null {
    if (!this.drawing || !this.presenting) return null;
    this.check(now);
    if (this.overSince !== undefined && now - this.overSince >= BEHIND_AFTER_US) return this.need.usual;
    if (lateUs !== null && lateUs > this.current + LOST_TRACK_US) return lateUs;
    return null;
  }
}
