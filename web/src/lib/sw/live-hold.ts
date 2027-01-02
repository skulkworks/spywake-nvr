// The live hold: how far a live view's pictures are held back so its boxes sit on the picture, and so that it plays evenly
// on a slow line. One per view, kept across the lanes that serve it (a switch of stream keeps it), in plain TypeScript so every rule is tested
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
// - On a line where large key pictures come late it is held longer, up to 2 s, by how late the pictures come (`PictureNeed`),
//   with boxes or without. "Picture soonest" is never held. Its pictures then wait for the decoder (`forLine`), still
//   compressed, so decoded memory sets that no limit, and the boxes have that time too.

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

/**
 * The numbers of `PictureNeed`. The apps have the same, and both are held to `shared-fixtures/slow-line.json`. In microseconds.
 */
export const LINE_HOLD = {
  /** The longest live is held for the line. */
  cap: 2_000_000,
  /** Later than this twice, the line doesn't carry the stream. No hold evens that. */
  hopeless: 4_000_000,
  window: 60_000_000,
  apart: 3_000_000,
  /** Later by less than this than they usually are, nothing is held for them: that is a good line. Once it is held, half of it. */
  uneven: 200_000,
  /** For decoding a large key, and for the next one that takes a little longer. */
  margin: 100_000,
  step: 50_000,
  /** It goes up as soon as more is needed, and down only when that much less is. */
  less: 200_000,
  /** A picture this much later than it was due has stood still. Less is only the time between two looks. */
  stopped: 50_000,
} as const;

/**
 * How long live has to be held so that a lane's pictures play evenly, by how late they come: when each is here, against its own
 * time on the server's clock. On a long line a large key picture takes a second to come, and all that follow it wait behind it.
 *
 * It is the worst that happened twice in the last minute, at least 3 s apart, and a little more. Keys come only every 1 to 10 s,
 * so a share of all pictures would miss them. One stall, however long, lets its pictures go at one moment and counts once.
 */
export class PictureNeed {
  /** The least and the most late of each second. */
  private seconds: { at: number; least: number; most: number }[] = [];
  private current = 0;

  /** None on a good line. */
  get needed() { return this.current; }

  /** One of the clocks was set: what came before says nothing about now. */
  clear() {
    this.seconds = [];
    this.current = 0;
  }

  observe(lateUs: number, now: number) {
    const late = Math.max(0, lateUs);
    const last = this.seconds.at(-1);
    if (last && now - last.at < 1_000_000) {
      last.least = Math.min(last.least, late);
      if (late <= last.most) return;
      last.most = late;
    } else {
      this.seconds = this.seconds.filter(({ at }) => at > now - LINE_HOLD.window);
      this.seconds.push({ at: now, least: late, most: late });
    }
    const wanted = this.wanted();
    if (!wanted || wanted > this.current || wanted <= this.current - LINE_HOLD.less) this.current = wanted;
  }

  private wanted() {
    let first = Infinity, last = -Infinity;
    // From the worst down: the first that makes two far enough apart.
    const twice = [...this.seconds].sort((a, b) => b.most - a.most).find(({ at }) => {
      first = Math.min(first, at);
      last = Math.max(last, at);
      return last - first >= LINE_HOLD.apart;
    })?.most ?? 0;
    const usual = this.seconds.map(({ least }) => least).sort((a, b) => a - b)[Math.floor((this.seconds.length - 1) / 2)] ?? 0;
    if (twice > LINE_HOLD.hopeless || twice - usual < (this.current ? LINE_HOLD.uneven / 2 : LINE_HOLD.uneven)) return 0;
    return Math.min(LINE_HOLD.cap, Math.ceil((twice + LINE_HOLD.margin) / LINE_HOLD.step) * LINE_HOLD.step);
  }
}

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
  private pictures = new PictureNeed();
  private drawing = false;
  /** Held at all: not with "Picture soonest". */
  private exact = false;
  private lineRoomUs = Infinity;
  private lineUs = 0;
  private held = false;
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
  follow(need: HoldNeed, now: number, pictures = this.pictures) {
    this.need = need;
    this.pictures = pictures;
    this.settled = false;
    this.check(now);
  }

  /**
   * Marks when the need went past the cap, at `now`: the need of the lane on screen changed (a record, a Timing, a
   * takeover), the room changed, or a picture was presented. A need back under the cap between two reads of `behind`
   * starts its second again.
   */
  check(now: number) {
    if (this.drawing && this.presenting && this.need.usual > this.carries) this.overSince ??= now;
    else this.overSince = undefined;
  }

  /** The view stopped presenting live pictures (hidden, paused, or showing recorded footage): nothing to say, nothing counted. */
  idle() {
    this.presenting = false;
    this.overSince = undefined;
  }

  /** Whether the view draws boxes now, and whether it holds its pictures for them ("Boxes exact"). */
  set(drawing: boolean, exact: boolean) {
    const holding = exact && drawing;
    this.exact = exact;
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
    if (!this.held) this.current = Math.min(this.current, this.roomUs);
  }

  /** The longest hold that what the view may keep compressed carries now: past it, the oldest that wait are due at once. */
  lineRoom(roomUs: number) {
    this.lineRoomUs = Math.max(0, roomUs);
    if (this.held) this.current = Math.min(this.current, this.lineRoomUs);
  }

  /**
   * The view showed a picture at once: the hold starts again from nothing and rises, and its second over the cap too. Held for
   * the line, it starts from how late that picture was (`lateUs`).
   */
  restart(now: number, lateUs = 0) {
    this.current = this.line ? Math.max(0, Math.min(this.target, lateUs)) : 0;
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
  /** The most the view holds for its boxes: 0.4 s, or less when its decoded memory carries less. */
  get cap() { return Math.min(HOLD_CAP_US, this.roomUs); }
  /** The longest its boxes can be waited for: a picture that is held longer for the line waits for them too. */
  private get carries() { return Math.max(this.cap, this.held ? this.current : 0); }
  /** What the line needs (`PictureNeed`), 0 when nothing is held for it. */
  get line() { return this.exact ? Math.min(this.pictures.needed, this.lineRoomUs) : 0; }
  /**
   * It is held for the line, or still on its way back from that. Its pictures then wait for the decoder, and the memory for
   * decoded ones sets it no limit.
   */
  get forLine() { return this.held; }
  /** Where the hold is going: what the line needs, or boxes while the view holds for them, at most the cap; else none. */
  get target() {
    const { line } = this;
    return Math.max(line, this.holding ? Math.min(line ? HOLD_CAP_US : this.cap, this.needed) : 0);
  }
  /** The hold now. */
  get value() { return this.current; }

  /**
   * The hold at `now` (µs, monotonic), moved towards its target since the last call. `lateUs`: how late the next picture to be
   * shown is already.
   */
  advance(now: number, lateUs = 0) {
    const { line, target } = this;
    if (line !== this.lineUs) {
      this.lineUs = line;
      this.settled = false;
    }
    if (line) this.held = true;
    else if (this.current <= (this.holding ? this.cap : 0)) this.held = false;
    const elapsed = this.updated === undefined ? 0 : Math.max(0, now - this.updated);
    this.updated = now;
    // One that comes late has stopped the picture already. Those after it follow at its distance, and none has to run.
    if (line && lateUs > this.current + LINE_HOLD.stopped && target > this.current) this.current = Math.min(target, lateUs);
    else {
      const step = elapsed * (this.settled ? SETTLED_RATE : HOLD_RATE);
      this.current += Math.max(-step, Math.min(step, target - this.current));
    }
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
