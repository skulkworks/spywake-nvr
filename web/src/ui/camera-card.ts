// The preview card's pictures on the camera screen: while the playhead is dragged, the card shows the nearest
// key picture of the camera's sub stream, from a second recorded lane used only for scrubbing;
// where the sub stream has no footage at the time and the main stream has, the main stream's (the owner's trial:
// a camera recording its main stream alone, footage from before the sub stream followed the event cues). The stream is
// chosen as every seek chooses it: by the footage each stream has (`covers`), and, exactly, by the gaps a lane
// answers with, or a scrub refused for want of footage (`range_gap`, which comes without a Gap notice): a sub lane's
// gap at a time the main stream covers is remembered, and the main stream asked there. A change of stream makes a new
// lane of the other stream in place of the old, as a seek does, and what the old one answered goes with it. A lane's
// recording window ends at about the time it was made: a gap or `range_gap` past that (near now, footage stored since)
// makes one fresh lane of the same stream first, and only its gap too falls back to the other stream.
// One scrub is in flight at a time; positions that come meanwhile are coalesced to the newest, which is asked for
// when the one in flight is answered (the lane's status says which asked-for time its picture answers). A scrub the
// lane never answers (refused for another reason) counts as answered with no picture after CARD_ANSWER_WAIT_MS. The lane is made on the
// first scrub, with a range around the time scrubbed to (`wantedUs`), and kept while the screen is away from live (the
// server closes it after 30 s without use, and it opens again on the next scrub); a scrub outside its range makes a
// new one there once nothing is in flight. The screen closes it when it turns live and when the dock goes, and
// suspends it when the session ends. A close while a scrub is in flight lets the lane go once that scrub is answered
// (or its wait ends, or its canvas goes first): a lane let go at once could close its socket while it is still
// connecting, after a drag of a few milliseconds that ends at live. No lane is asked for without a scrub. The card
// has a picture only while the playhead is dragged: when the drag ends its picture goes (the lane stays, and lets the
// picture's frame go), so the hover card that may follow never shows the last dragged picture under another time.
import type { PlaybackStatus } from '../lib/sw/playback';
import type { Clock } from './grid-pictures';

export const CARD_ANSWER_WAIT_MS = 1_000;
/**
 * A lane's recording window is taken to end this long before the server time the lane was made: the newest seconds
 * then may not have been stored yet. A gap (or `range_gap`) at a later time is past the window, not a want of footage.
 */
export const CARD_WINDOW_SLACK_US = 10_000_000;
/** The gaps a lane answered with kept per stream, newest last. */
const MAX_CARD_HOLES = 64;

export type CardStream = 'main' | 'sub';

export type CardView = {
  /** The lane wanted: a new number asks for a new canvas and lane, null for none. */
  readonly lane: number | null;
  /** The time of the picture on the card's canvas, or null. */
  readonly pictureUs: number | null;
  /** The last answer had no key picture for the time asked, of either stream: the card says so. */
  readonly noPicture: boolean;
};

export type CardLane = {
  /** The times the lane can be asked for; a scrub outside them makes a new lane. */
  readonly range: { readonly start_us: number; readonly end_us: number };
  readonly status: PlaybackStatus;
  onStatus(listener: (status: PlaybackStatus) => void): () => void;
  scrub(at: number): void;
  /** Its picture is no longer shown and will not be drawn again: its frame is let go. */
  putAway(): void;
  /** The stream it plays; a lane without one is taken as the sub stream's. */
  readonly profile?: CardStream;
};

/** Counted for tests (only in the test build; 0 in the shipped one): scrubs asked of the lane, answered, positions coalesced, and the one in flight (0 or 1). */
export type CardReadout = CardView & { asked: number; answered: number; coalesced: number; inFlight: number };

const NONE: CardView = { lane: null, pictureUs: null, noPicture: false };

export class CardPictures {
  private state: CardView = NONE;
  private lanes = 0;
  private lane?: CardLane;
  private stopListening?: () => void;
  private wanted: number | null = null;
  private flying: number | null = null;
  // The time last answered: asking for it again would bring the same picture.
  private lastAnswered: number | null = null;
  private cancelWait?: () => void;
  private closing = false;
  private dragging = false;
  private asked = 0;
  private answered = 0;
  private coalesced = 0;
  private disposed = false;
  /** The stream of the lane wanted (the next one made, or the one attached). */
  private laneStream: CardStream = 'sub';
  /** Times each stream's lane answered with a gap: that stream has no footage there. */
  private readonly holes: Record<CardStream, { startUs: number; endUs: number }[]> = { main: [], sub: [] };
  /** The server time the attached lane was made, when known: its recording window ends about then. */
  private laneMadeUs: number | null = null;
  /** The lane wanted was made fresh for a gap past the old one's window: a gap on it falls back. */
  private freshPastWindow = false;

  /**
   * `covers` says whether a stream's footage reaches a time, from the footage known (its earliest to its last end):
   * the card's lane is the sub stream's where it does, else the main stream's. Without it, always the sub stream's.
   * `serverNowUs` dates each lane, for its recording window; without it every gap falls back at once.
   */
  constructor(private readonly clock: Clock, private readonly changed: (view: CardView) => void,
    private readonly covers: (stream: CardStream, timeUs: number) => boolean = (stream) => stream === 'sub',
    private readonly serverNowUs?: () => number) {}

  get view(): CardView { return this.state; }
  /** The stream the lane wanted plays: the canvas made for `view.lane` makes a lane of this stream. */
  get stream(): CardStream { return this.laneStream; }
  /** The time to scrub to next, which a new lane's range is made around; null when there is none. */
  get wantedUs(): number | null { return this.wanted; }
  get timers(): number { return this.cancelWait ? 1 : 0; }
  readout(): CardReadout {
    return { ...this.state, asked: this.asked, answered: this.answered, coalesced: this.coalesced, inFlight: this.flying === null ? 0 : 1 };
  }

  /** The time under the dragged playhead, or null when the drag ends. */
  scrub(timeUs: number | null) {
    if (this.disposed) return;
    if (timeUs === null) {
      // The drag ended: nothing more is asked, and its picture is not shown again (the lane lets its frame go); the
      // next drag asks afresh.
      this.dragging = false;
      this.wanted = null;
      this.lastAnswered = null;
      this.lane?.putAway();
      this.set({ pictureUs: null, noPicture: false });
      return;
    }
    this.dragging = true;
    this.closing = false;
    if (this.wanted === timeUs && (this.flying === timeUs || this.flying === null)) return;
    if (__SW_TEST_HOOKS__ && this.wanted !== null && this.flying !== null && this.wanted !== this.flying) this.coalesced++;
    this.wanted = timeUs;
    if (this.state.lane === null) {
      this.laneStream = this.streamFor(timeUs) ?? 'sub';
      this.set({ lane: ++this.lanes });
    } else this.next();
  }

  attach(lane: CardLane) {
    if (this.disposed) return;
    this.detach(this.lane);
    this.lane = lane;
    this.laneMadeUs = this.serverNowUs?.() ?? null;
    this.stopListening = lane.onStatus((status) => this.update(status));
    this.next();
  }

  /** The lane's canvas went. A close waiting for its scrub's answer is done: nothing more can come. */
  detach(lane: CardLane | undefined) {
    if (!lane || lane !== this.lane) return;
    this.stopListening?.();
    this.stopListening = undefined;
    this.lane = undefined;
    this.flying = null;
    this.lastAnswered = null;
    this.stopWaiting();
    if (this.closing) this.letGo();
  }

  /** No more card pictures for now: the lane is let go, once the scrub in flight (if any) is answered. */
  close() {
    this.wanted = null;
    if (this.lane && this.flying !== null) this.closing = true;
    else this.letGo();
  }

  /** The session ended (the page's media worker stops with it): the lane goes at once. */
  suspend() {
    this.letGo();
  }

  dispose() {
    this.letGo();
    this.disposed = true;
  }

  private letGo() {
    // Gaps answered before may have footage by the next drag (a gap that reached now).
    this.holes.main.length = 0;
    this.holes.sub.length = 0;
    this.freshPastWindow = false;
    this.closing = false;
    this.dragging = false;
    this.detach(this.lane);
    this.wanted = null;
    this.set(NONE);
  }

  private next() {
    const lane = this.lane;
    if (!lane || this.flying !== null || this.wanted === null) return;
    if (this.wanted === this.lastAnswered) return;
    const at = this.wanted;
    const stream = this.streamFor(at) ?? this.laneStream;
    if (at < lane.range.start_us || at >= lane.range.end_us || stream !== (lane.profile ?? 'sub')) {
      // Outside the lane's range, or a time of the other stream: a new lane, made around this time, of the stream
      // there, whose canvas takes the place of the old (until it draws, the card has no picture).
      this.detach(lane);
      this.laneStream = stream;
      this.freshPastWindow = false;
      this.set({ lane: ++this.lanes, pictureUs: null, noPicture: false });
      return;
    }
    this.flying = at;
    if (__SW_TEST_HOOKS__) this.asked++;
    lane.scrub(at);
    this.cancelWait = this.clock.after(CARD_ANSWER_WAIT_MS, () => {
      this.cancelWait = undefined;
      if (this.flying === at) this.answer(null, true);
    });
  }

  private update(status: PlaybackStatus) {
    const at = this.flying;
    if (at === null || status.phase === 'positioning' || status.phase === 'opening') return;
    // Refused for want of footage of this stream (no Gap notice comes with it): as a gap at just this time.
    const refused = status.refused?.asked === at && status.refused.code === 'range_gap';
    if (!refused && status.asked !== at) return;
    const gap = refused ? { start_us: at, end_us: at + 1 } : status.gap;
    const inGap = gap !== null && gap.start_us <= at && at < gap.end_us;
    if (inGap && !this.freshPastWindow && this.laneMadeUs !== null && at >= this.laneMadeUs - CARD_WINDOW_SLACK_US
      && this.dragging && !this.closing) {
      // Past the lane's recording window: footage stored since it was made is not in it. One fresh lane of the same
      // stream asks again; only its gap or refusal too falls back to the other stream.
      this.flying = null;
      this.stopWaiting();
      this.detach(this.lane);
      this.freshPastWindow = true;
      this.set({ lane: ++this.lanes, pictureUs: null, noPicture: false });
      return;
    }
    if (!inGap && status.displayed) this.freshPastWindow = false;
    if (inGap) {
      // This stream has nothing here: remembered, and the other stream asked for the same time when it has footage.
      const own = this.lane?.profile ?? 'sub';
      const holes = this.holes[own];
      holes.push({ startUs: gap.start_us, endUs: gap.end_us });
      if (holes.length > MAX_CARD_HOLES) holes.shift();
      const other = this.streamFor(at);
      if (other !== null && other !== own && this.dragging && !this.closing) {
        this.flying = null;
        this.stopWaiting();
        this.next();
        return;
      }
    }
    this.answer(inGap ? null : status.displayed?.ptsUs ?? null, inGap || !status.displayed);
  }

  /** The stream whose key picture the card shows at `timeUs`: the sub stream's where it has footage, else main's; null for neither. */
  private streamFor(timeUs: number): CardStream | null {
    for (const stream of ['sub', 'main'] as const) {
      if (this.covers(stream, timeUs) && !this.holes[stream].some((h) => h.startUs <= timeUs && timeUs < h.endUs)) return stream;
    }
    return null;
  }

  private answer(pictureUs: number | null, none: boolean) {
    const at = this.flying;
    this.flying = null;
    this.stopWaiting();
    if (__SW_TEST_HOOKS__) this.answered++;
    this.lastAnswered = at;
    if (this.closing) {
      this.letGo();
      return;
    }
    // An answer after the drag ended is not shown, and its picture's frame is let go.
    if (!this.dragging) {
      this.lastAnswered = null;
      this.lane?.putAway();
      return;
    }
    this.set({ pictureUs: none ? null : pictureUs, noPicture: none });
    this.next();
  }

  private stopWaiting() {
    this.cancelWait?.();
    this.cancelWait = undefined;
  }

  private set(change: Partial<CardView>) {
    const next = { ...this.state, ...change };
    if (next.lane === this.state.lane && next.pictureUs === this.state.pictureUs && next.noPicture === this.state.noPicture) return;
    this.state = next;
    this.changed(next);
  }
}
