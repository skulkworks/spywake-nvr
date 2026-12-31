import type { MediaCommand, MediaReply } from './api';

type Probe = Extract<MediaCommand, { type: 'clock' }>;
type Reply = Extract<MediaReply, { type: 'clock' }>;
type Sample = { offsetUs: number; rttUs: number };
export type ClockReading = Sample & { uncertaintyUs: number };

export function clockSample(t0: number, t1: number, t2: number, t3: number): Sample | null {
  if (![t0, t1, t2, t3].every(Number.isSafeInteger) || t3 < t0 || t2 < t1) return null;
  const rttUs = (t3 - t0) - (t2 - t1);
  if (rttUs < 0) return null;
  return { offsetUs: ((t1 - t0) + (t2 - t3)) / 2, rttUs };
}

/** How long a round trip or a picture says something about the clock: longer, and the two clocks may have drifted apart by milliseconds. */
const WINDOW_US = 90_000_000;
/** From the first round trip on the estimate goes straight to a better one for this long: nothing is held by it yet. */
const START_US = 2_000_000;
/**
 * How fast it goes there later: 10 ms a second, the rate at which a settled hold follows what its boxes need
 * (`SETTLED_RATE`), so pictures and boxes stay together and nobody sees it.
 */
const RATE = 0.01;
/** Two readings this far apart are of a clock that was set, when their round trips can't explain it. */
const SET_US = 50_000;

/**
 * The server's clock less this device's. A round trip says it to within half its length, so the quickest one counts: a
 * burst sent while a grid's first pictures filled the line had them all half a second late, and put the clock 0.28 s
 * wrong for 20 s (2026-12-29). What is known of the pictures counts too: none comes before the server had it.
 */
export class ClockEstimate {
  private offset: number | null = null;
  private at = 0;
  private since = 0;
  private recent: (Sample & { at: number })[] = [];
  /** The quickest of them, the newest of two alike. */
  private best?: Sample;
  /** The least it can be, by the pictures that came. */
  private floor: { offsetUs: number; at: number } | null = null;
  /** The last reading that contradicts the one held. */
  private odd: Sample | null = null;

  private get target() { return Math.max(this.best?.offsetUs ?? -Infinity, this.floor?.offsetUs ?? -Infinity); }

  private quickest() {
    return this.best = this.recent.reduce<Sample | undefined>((best, sample) => !best || sample.rttUs <= best.rttUs ? sample : best, undefined);
  }

  /** One more round trip. True when it shows that one of the clocks was set: the estimate has jumped to the new time. */
  add(sample: Sample, nowUs: number): boolean {
    this.advance(nowUs);
    this.recent = this.recent.filter(({ at }) => at > nowUs - WINDOW_US);
    if (this.floor && this.floor.at <= nowUs - WINDOW_US) this.floor = null;
    const held = this.quickest();
    if (held && sample.rttUs > Math.max(4 * held.rttUs, 200_000)) return false;
    // Two round trips can differ by half of both together. More, and they aren't of the same clock.
    const apart = (other: Sample, least: number) => Math.abs(other.offsetUs - sample.offsetUs) > Math.max(least, (other.rttUs + sample.rttUs) / 2);
    const set = held !== undefined && apart(held, SET_US);
    if (set) {
      if (!this.odd || apart(this.odd, 10_000)) { this.odd = sample; return false; }
      this.recent = [];
      this.floor = null;
    }
    this.odd = null;
    this.recent.push({ ...sample, at: nowUs });
    this.quickest();
    if (this.offset === null) this.since = nowUs;
    if (set || nowUs - this.since < START_US) this.offset = this.target;
    return set;
  }

  /** A picture the server got at `arrivalUs` has come. */
  came(arrivalUs: number, nowUs: number) {
    const offsetUs = arrivalUs - nowUs;
    if (!this.floor || offsetUs >= this.floor.offsetUs || this.floor.at <= nowUs - WINDOW_US) this.floor = { offsetUs, at: nowUs };
    if (this.offset !== null && this.offset < offsetUs) {
      this.advance(nowUs);
      this.offset = Math.max(this.offset, offsetUs);
    }
  }

  read(nowUs: number): ClockReading | null {
    this.advance(nowUs);
    if (this.offset === null) return null;
    const rttUs = this.best?.rttUs ?? 0;
    return { offsetUs: this.offset, rttUs, uncertaintyUs: rttUs / 2 + Math.abs(this.offset - this.target) };
  }

  private advance(nowUs: number) {
    const most = Math.max(0, nowUs - this.at) * RATE;
    if (this.offset !== null) this.offset += Math.max(-most, Math.min(most, this.target - this.offset));
    this.at = Math.max(this.at, nowUs);
  }
}

export const monotonicUs = () => Math.round((performance.timeOrigin + performance.now()) * 1000);

const PROBES = 5;
const SPACING_MS = 200;
/** After the burst at the start, one at a time: some come while the line is quiet. The server takes one every 2 s. */
const EVERY_MS = 2_500;
/** Probes not answered yet that are waited for. */
const PENDING = 8;
const WAKE_SLIP_US = 2_000_000;

export class LiveClock {
  estimate = new ClockEstimate();
  private id = 0;
  private pending = new Map<number, number>();
  private timer?: ReturnType<typeof setTimeout>;
  private sent = 0;
  private running = false;

  constructor(private readonly send: (probe: Probe) => void, private readonly realign: () => void,
    private readonly now = monotonicUs) {}

  start() {
    this.stop();
    this.running = true;
    this.sent = 0;
    this.probe();
  }

  wake() {
    if (!this.running) return;
    this.estimate = new ClockEstimate();
    this.realign();
    this.start();
  }

  stop() {
    this.running = false;
    clearTimeout(this.timer);
    this.pending.clear();
  }

  reply(reply: Reply, receivedUs: number) {
    const t0 = this.pending.get(reply.id);
    if (t0 === undefined || t0 !== reply.client_us) return;
    this.pending.delete(reply.id);
    const sample = clockSample(t0, reply.server_rx_us, reply.server_tx_us, receivedUs);
    if (sample && this.estimate.add(sample, receivedUs)) this.realign();
  }

  private after(ms: number, action: () => void) {
    clearTimeout(this.timer);
    const due = this.now() + ms * 1_000;
    this.timer = setTimeout(() => {
      if (!this.running) return;
      if (this.now() - due >= WAKE_SLIP_US) this.wake();
      else action();
    }, ms);
  }

  private probe() {
    const id = ++this.id;
    const client_us = this.now();
    this.pending.set(id, client_us);
    for (const old of this.pending.keys()) if (old <= id - PENDING) this.pending.delete(old);
    // Schedule from when each send actually happens so throttled timers cannot bunch.
    this.after(++this.sent < PROBES ? SPACING_MS : EVERY_MS, () => this.probe());
    this.send({ type: 'clock', id, client_us });
  }
}
