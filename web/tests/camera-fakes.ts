// Fakes shared by the camera screen's unit tests: a clock that moves only when told, and a live view that reports
// only what a test makes it report.
import type { Profile } from '../src/lib/sw/api';
import type { LiveChange, LiveStats } from '../src/lib/sw/live';
import type { Clock, PictureClient, StreamsHealth } from '../src/ui/grid-pictures';

/** A clock that moves only when told; timers run in time order. */
export class FakeClock implements Clock {
  time = 0;
  private timers: { at: number; run: () => void; id: number }[] = [];
  private issued = 0;
  now() { return this.time; }
  after(ms: number, run: () => void) {
    const id = ++this.issued;
    this.timers.push({ at: this.time + ms, run, id });
    return () => { this.timers = this.timers.filter((timer) => timer.id !== id); };
  }
  advance(ms: number) {
    const end = this.time + ms;
    for (;;) {
      this.timers.sort((a, b) => a.at - b.at || a.id - b.id);
      const next = this.timers[0];
      if (!next || next.at > end) break;
      this.timers.shift();
      this.time = next.at;
      next.run();
    }
    this.time = end;
  }
  get pending() { return this.timers.length; }
}

/** A live view that records what it is told and reports the counters a test sets. */
export class FakeClient implements PictureClient {
  calls: string[] = [];
  health: (StreamsHealth | undefined)[] = [];
  closed = false;
  current: Partial<LiveStats> | null = null;
  private listeners = new Set<(change: LiveChange) => void>();
  private pictured = false;
  readonly pageWorkMs = 0;
  stats() { return this.current ? [this.current as LiveStats] : []; }
  pause(index: number) { this.calls.push(`pause ${index}`); }
  resume(index: number) { this.calls.push(`resume ${index}`); }
  updateHealth(index: number, health?: StreamsHealth) { this.calls.push(`health ${index}`); this.health.push(health); }
  onChange(listener: (change: LiveChange) => void) {
    this.listeners.add(listener);
    if (this.pictured) listener({ kind: 'first-picture', index: 0 });
    return () => { this.listeners.delete(listener); };
  }
  close() { this.closed = true; this.calls.push('close'); }
  select(index: number, profile?: Profile) { this.calls.push(`select ${index} ${profile ?? 'usual'}`); }
  tryMain(index: number) { this.calls.push(`try-main ${index}`); }
  get listening() { return this.listeners.size; }
  /** As the view says neither stream can be played (`streams`), or that one can again (null). */
  unplayable(streams: Extract<LiveChange, { kind: 'unplayable' }>['streams']) {
    for (const listener of this.listeners) listener({ kind: 'unplayable', index: 0, streams });
  }
  /** Draws pictures: the counter rises by `count`, and the first one is told as it happens. */
  draw(count = 1, width = 3840, height = 2160) {
    this.current = { ...(this.current ?? {}), drawn: (this.current?.drawn ?? 0) + count, width, height, firstMs: this.current?.firstMs ?? 1 };
    if (!this.pictured) {
      this.pictured = true;
      for (const listener of this.listeners) listener({ kind: 'first-picture', index: 0 });
    }
  }
}
