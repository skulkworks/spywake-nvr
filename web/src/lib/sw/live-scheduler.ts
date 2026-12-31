export type ReadyFrame<T> = { frame: VideoFrame; info: T; dueUs: number; bytes: number };
/** A picture taken with its place in the budget held: `release` gives the place back (once). */
export type HeldFrame<T> = ReadyFrame<T> & { release?: () => void };

export class DecodedBudget {
  private used = 0;

  constructor(private readonly ceiling: number | (() => number) = DECODED_POOL_BYTES, private readonly shared?: DecodedBudget) {}

  fits(bytes: number): boolean {
    const limit = typeof this.ceiling === 'number' ? this.ceiling : this.ceiling();
    return this.used + bytes <= limit && (this.shared?.fits(bytes) ?? true);
  }
  get retained() { return this.used; }

  reserve(bytes: number) {
    if (!this.fits(bytes) || (this.shared && !this.shared.reserve(bytes))) return false;
    this.used += bytes;
    return true;
  }

  release(bytes: number) { this.used -= bytes; this.shared?.release(bytes); }
}

const DECODED_POOL_BYTES = 512 * 1024 * 1024;
export const DECODED_LANE_BYTES = 128 * 1024 * 1024;
export const DEFAULT_GRID_DELAY_US = 15_000;
export const LIVE_DELAY_BUDGET_US = 65_000;

type Queue = { oldest: number; evict(): void };
type ArchiveClaim = { reclaim: (limit: number) => void; minimum: () => number };

export class LiveDecodedPool {
  private readonly lanes = new Set<LiveDecodedLane>();
  /** Hidden lanes that may still hold a picture kept on screen (taken with hold), until it is let go. */
  private readonly hidden = new Set<LiveDecodedLane>();
  private ceiling = DECODED_POOL_BYTES;
  private readonly shared = new DecodedBudget(() => this.ceiling);
  private readonly archive = new DecodedBudget(() => Math.max(0, this.ceiling - this.liveClaims()), this.shared);
  private readonly archiveViews = new Map<DecodedBudget, ArchiveClaim>();

  lane() { return new LiveDecodedLane(this); }
  get capacity() { return this.ceiling; }

  archiveView(reclaim: ArchiveClaim['reclaim'], minimum = () => 0) {
    const budget = new DecodedBudget(DECODED_LANE_BYTES, this.archive);
    this.archiveViews.set(budget, { reclaim, minimum });
    return { budget, close: () => this.archiveViews.delete(budget) };
  }

  display(lane: LiveDecodedLane, visible: boolean) {
    if (visible) {
      this.hidden.delete(lane);
      this.lanes.add(lane);
    } else {
      while (lane.evict()) { /* Release a hidden lane's ready pictures. */ }
      this.lanes.delete(lane);
      this.hidden.add(lane);
    }
    this.rebalance();
  }

  limit(lane: LiveDecodedLane) {
    return Math.max(lane.minimum, Math.min(DECODED_LANE_BYTES, Math.floor(this.ceiling / Math.max(1, this.lanes.size))));
  }

  /** What `lane` can hold now: its share, less what other lanes and recorded views take of the pool. */
  room(lane: LiveDecodedLane) {
    const free = Math.max(0, this.ceiling - this.liveClaims() - this.archive.retained);
    return Math.min(this.limit(lane), Math.max(lane.minimum, lane.retained) + free);
  }

  /** What live lanes take: each shown lane its two-picture floor or more, and the pictures hidden lanes still keep. */
  private liveClaims() {
    let held = 0;
    for (const lane of this.hidden) {
      if (lane.retained > 0) held += lane.retained;
      else this.hidden.delete(lane);
    }
    for (const lane of this.lanes) held += Math.max(lane.minimum, lane.retained);
    return held;
  }

  fits(lane: LiveDecodedLane, bytes: number) {
    if (!this.lanes.has(lane) || lane.retained + bytes > this.limit(lane)) return false;
    const increase = Math.max(lane.minimum, lane.retained + bytes) - Math.max(lane.minimum, lane.retained);
    const fits = () => this.liveClaims() + this.archive.retained + increase <= this.ceiling;
    if (fits() || lane.retained + bytes > lane.minimum) return fits();
    // Inside its reservation, a shown lane is first given back the room hidden lanes' kept pictures take.
    for (const other of this.hidden) {
      if (other.letGoKept() && fits()) return true;
    }
    return fits();
  }

  reserve(lane: LiveDecodedLane, bytes: number) {
    return this.fits(lane, bytes) && this.shared.reserve(bytes);
  }

  release(bytes: number) { this.shared.release(bytes); }

  rebalance() {
    this.ceiling = Math.max(DECODED_POOL_BYTES, [...this.lanes].reduce((sum, lane) => sum + lane.minimum, 0));
    for (const lane of this.lanes) {
      while (lane.retained > this.limit(lane) && lane.evict()) { /* Reclaim above the new lane cap. */ }
    }
    // Over the pool (a shown lane's reservation grew, or a lane came into view), hidden lanes' kept pictures go first:
    // no one draws them until their view shows again, so they go before a shown lane's pictures or a recorded one.
    for (const lane of this.hidden) {
      if (this.liveClaims() + this.archive.retained <= this.ceiling) break;
      lane.letGoKept();
    }
    for (const lane of this.lanes) {
      while (this.liveClaims() + this.archive.retained > this.ceiling && lane.retained > lane.minimum && lane.evict()) {
        // Keep the two-picture reservation for every displayed lane.
      }
    }
    const archiveLimit = Math.max(0, this.ceiling - this.liveClaims());
    // Give every archive a chance to release read-ahead before closing any of them.
    for (const keepMinimum of [true, false]) {
      for (const [budget, { reclaim, minimum }] of this.archiveViews) {
        while (this.archive.retained > archiveLimit && budget.retained > 0) {
          const before = budget.retained;
          const limit = Math.max(keepMinimum ? minimum() : 0, before - (this.archive.retained - archiveLimit));
          if (limit >= before) break;
          reclaim(limit);
          if (budget.retained >= before) break;
        }
      }
    }
  }
}

class LiveDecodedLane {
  private shown = false;
  private bytes = 0;
  private used = 0;
  private letGo?: () => void;
  readonly queues = new Set<Queue>();

  constructor(private readonly pool: LiveDecodedPool) {}

  get retained() { return this.used; }
  get minimum() { return 2 * this.bytes; }

  show(visible: boolean) {
    if (visible === this.shown) return;
    this.shown = visible;
    this.pool.display(this, visible);
  }

  pictureSize(bytes: number) {
    if (bytes === this.bytes) return;
    this.bytes = bytes;
    if (this.shown) this.pool.rebalance();
  }

  fits(bytes: number) { return this.pool.fits(this, bytes); }
  /** The most this lane may hold in decoded pictures now: its share of the pool. */
  get limit() { return this.pool.limit(this); }
  /** The most this lane can hold now: its share, or less while other lanes and recorded views hold the pool. */
  get room() { return this.pool.room(this); }

  /**
   * The lane keeps a picture taken with hold (on screen, to draw again): `letGo` drops it, so the pool can take its
   * place back while the lane is hidden. Undefined when nothing is kept.
   */
  keeping(letGo: (() => void) | undefined) { this.letGo = letGo; }

  /** Drops the kept picture, if any: true when one was let go. */
  letGoKept() {
    const letGo = this.letGo;
    this.letGo = undefined;
    letGo?.();
    return letGo !== undefined;
  }

  reserve(bytes: number) {
    if (!this.pool.reserve(this, bytes)) return false;
    this.used += bytes;
    return true;
  }

  release(bytes: number) { this.used -= bytes; this.pool.release(bytes); }

  evict() {
    let oldest: Queue | undefined;
    for (const queue of this.queues) if (!oldest || queue.oldest < oldest.oldest) oldest = queue;
    const before = this.used;
    oldest?.evict();
    return this.used < before;
  }
}

export const liveDecodedPool = new LiveDecodedPool();
const standaloneDecodedBudget = new DecodedBudget();

export function frameBytes(frame: VideoFrame, bitDepth = 8) {
  // Opaque decoder output (no format) is drawable but not copyable: asking its size only throws.
  if (frame.format !== null) try {
    const size = frame.allocationSize({ rect: { x: 0, y: 0, width: frame.codedWidth, height: frame.codedHeight } });
    if (size > 0) return size;
  } catch { /* Some output with a format is not copyable either. */ }
  const wide = bitDepth > 8 || /P(?:10|12)/.test(frame.format ?? '');
  return Math.ceil(frame.codedWidth * frame.codedHeight * (wide ? 3 : 1.5));
}

export class LiveReadyQueue<T extends { ptsUs: number; still: boolean }> {
  private readonly frames: ReadyFrame<T>[] = [];
  private readonly budget: DecodedBudget | LiveDecodedLane;
  private retained = 0;

  /** `discarded`: `overdue` when a later picture is due already, not when there is no room for it. */
  constructor(private readonly discarded: (info: T, countDrop: boolean, overdue: boolean) => void, shared = standaloneDecodedBudget,
    private readonly lane?: LiveDecodedLane) {
    this.budget = lane ?? new DecodedBudget(DECODED_LANE_BYTES, shared);
  }

  get length() { return this.frames.length; }
  visit(visit: (info: T) => void) {
    for (const { info } of this.frames) visit(info);
  }
  get nextPicture() { return this.frames[0]?.info; }
  get retainedBytes() { return this.retained; }
  get oldest() { return this.frames[0]?.info.ptsUs ?? Infinity; }
  evict() { this.drop(); }

  push(frame: VideoFrame, info: T, first: boolean, limit: number, bitDepth?: number, bytes = frameBytes(frame, bitDepth)) {
    while (this.frames.length) {
      const fits = this.budget.fits(bytes);
      if (fits && this.frames.length < limit) break;
      this.drop(fits && first && this.frames.length > 1 ? 1 : 0);
    }
    if (this.lane) while (!this.budget.fits(bytes) && this.lane.evict()) { /* Evict from the same tile during handoff. */ }
    if (!this.budget.reserve(bytes)) {
      frame.close();
      this.discarded(info, true, false);
      return false;
    }
    let index = this.frames.length;
    while (index && this.frames[index - 1].info.ptsUs > info.ptsUs) index--;
    this.frames.splice(index, 0, { frame, info, dueUs: 0, bytes });
    this.retained += bytes;
    this.lane?.queues.add(this);
    return true;
  }

  /**
   * The picture due now, or null. `hold`: the picture stays counted in the budget after it leaves the queue (a view
   * that keeps the picture on screen to draw it again), until the taken picture's `release`.
   */
  take(now: number, shiftUs: number, floor: number, first: boolean, lateToleranceUs = -Infinity, countDrops = true,
    presentationFloor = -Infinity, hold = false): HeldFrame<T> | null {
    while (this.frames[0]?.info.ptsUs < floor) this.drop(0, countDrops);
    let index = -1;
    for (let i = 0; i < this.frames.length; i++) {
      const candidate = this.frames[i];
      const due = Math.max(candidate.info.ptsUs, presentationFloor) + shiftUs;
      if (!candidate.info.still && due > now) break;
      index = i;
      if (first || due >= now - lateToleranceUs) break;
    }
    if (index < 0) return null;
    while (index-- > 0) this.drop(0, countDrops, true);
    const selected: HeldFrame<T> = this.frames.shift()!;
    if (hold) {
      this.retained -= selected.bytes;
      if (!this.frames.length) this.lane?.queues.delete(this);
      const budget = this.budget;
      let held = true;
      selected.release = () => {
        if (!held) return;
        held = false;
        budget.release(selected.bytes);
      };
    } else this.release(selected.bytes);
    selected.dueUs = selected.info.still ? now : Math.max(selected.info.ptsUs, presentationFloor) + shiftUs;
    return selected;
  }

  clear(countDrops = true) { while (this.frames.length) this.drop(0, countDrops); }

  private drop(index = 0, countDrop = true, overdue = false) {
    const [item] = this.frames.splice(index, 1);
    this.release(item.bytes);
    item.frame.close();
    this.discarded(item.info, countDrop, overdue);
  }

  private release(bytes: number) {
    this.retained -= bytes;
    this.budget.release(bytes);
    if (!this.frames.length) this.lane?.queues.delete(this);
  }
}

/** Pictures of headroom a held view keeps in its decoded memory: one being decoded in, one due or late. */
const ROOM_MARGIN = 2;

/**
 * The longest hold a view's decoded memory carries: with `limitBytes` for its pictures of `pictureBytes`
 * each, one every `framePeriodUs`, less one picture kept on screen (`kept`) and a margin, the pictures between the
 * newest and the one due all stay queued. Unlimited before the picture size is known.
 */
export function holdRoomUs(limitBytes: number, pictureBytes: number, framePeriodUs: number, kept = false) {
  if (pictureBytes <= 0) return Infinity;
  const pictures = Math.floor(limitBytes / pictureBytes) - (kept ? 1 : 0) - ROOM_MARGIN;
  return Math.max(0, pictures - 1) * framePeriodUs;
}

export function readyLimit(holdUs: number, framePeriodUs: number) {
  return Math.ceil(holdUs / framePeriodUs) + 4;
}

export function estimatePeriod(previous: number, elapsed: number, floorUs = 16_000) {
  if (elapsed <= 0) return previous;
  const sample = Math.min(200_000, Math.max(floorUs, elapsed));
  return previous ? (3 * previous + sample) / 4 : sample;
}

export function handoffFloor(lastAlignedPts: number, incomingAlignment: number, period: number, paired: boolean) {
  return lastAlignedPts - incomingAlignment + (paired ? period / 2 : 0);
}
