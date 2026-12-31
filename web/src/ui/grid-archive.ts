import type { Info, Profile, Range } from '../lib/sw/api';
import { ArchiveClient } from '../lib/sw/archive';
import type { Control } from '../lib/sw/control';
import type { TilePlace } from '../lib/sw/decoder';
import { chooseStream, type DeviceSize } from '../lib/sw/stream-choice';
import type { Recording } from './camera-dock';
import { laneRange } from './camera-playback';
import { streamFootageCovers } from './camera-switcher';
import { nearestStill, stillAsk, stillFetcher, timedStillFetcher, timedStillListFetcher, timesFetcher } from './stills';
import { outgrown, partCovers } from './tile-picture';
import { DAY_US, SEC_US } from './timeline/units';

/**
 * A recorded picture being read onto a canvas (`GridArchive.read`): `place` says what the canvas is to hold from now on. Not
 * to be called once the read has answered with a still picture: its canvas then holds what it was last told.
 */
export type GridRead = { place(place: TilePlace): void };

/** The reason a read is aborted with when the last picture it drew stays on screen (a player paused or replaced). */
export const PICTURE_STAYS = 'picture stays';

export type GridArchiveStreams = 'sub-main' | 'sub' | 'main' | 'none';

export function gridArchiveStreams(recording: Recording, at: number, now: number): GridArchiveStreams {
  if (recording.kind === 'unknown') return 'sub-main';
  const sub = streamFootageCovers(recording, 'sub', at, now);
  const main = streamFootageCovers(recording, 'main', at, now);
  return sub && main ? 'sub-main' : sub ? 'sub' : main ? 'main' : 'none';
}

export type GridStreamCoverage = Record<Profile, readonly Range[]>;
export type GridCoverage = ReadonlyMap<string, GridStreamCoverage>;
export const GRID_ARCHIVE_LIMIT = 3;
const SYNC_US = SEC_US;
const SCRUB_TIMEOUT_MS = 8_000;
// The server searches one cadence either side (at most 60 s, also its fallback for a disabled schedule).
const MAX_STILL_SEARCH_US = 60 * SEC_US;

const profiles = ['sub', 'main'] as const;
const covers = (runs: readonly Range[], at: number) => runs.some((run) => run.start_us <= at && at < run.end_us);

export function coveredGridStreams(runs: GridStreamCoverage, at: number): GridArchiveStreams {
  return covers(runs.sub, at) ? covers(runs.main, at) ? 'sub-main' : 'sub' : covers(runs.main, at) ? 'main' : 'none';
}

export function gridRecordedProfile(streams: GridArchiveStreams, display: DeviceSize, sub: DeviceSize | undefined, pressure: boolean) {
  return chooseStream({
    display, sub, pressure,
    subAvailable: streams === 'sub' || streams === 'sub-main',
    mainAvailable: streams === 'main' || streams === 'sub-main',
  }).profile ?? undefined;
}

export function gridPlaybackTiles(coverage: GridCoverage, at: number): Set<string> {
  const selected = new Set<string>();
  for (const [camera, runs] of coverage) {
    if (coveredGridStreams(runs, at) !== 'none') selected.add(camera);
    if (selected.size === GRID_ARCHIVE_LIMIT) break;
  }
  return selected;
}

export function gridRecordingStarts(coverage: GridCoverage): number[] {
  const starts = new Set<number>();
  for (const { main, sub } of coverage.values()) {
    const runs = [...sub, ...main].sort((a, b) => a.start_us - b.start_us);
    let end = -1;
    for (const run of runs) {
      if (run.start_us >= end) starts.add(run.start_us);
      end = Math.max(end, run.end_us);
    }
  }
  return [...starts].sort((a, b) => a - b);
}

export function gridRecordingNeighbours(starts: readonly number[], at: number) {
  const next = starts.find((start) => start > at) ?? null;
  const previous = starts.findLast((start) => start < at) ?? null;
  return { previous, next };
}

/** `partial`: the canvas may not hold all it was last told to, so the picture is worth reading again. */
export type GridFrame = { kind: 'picture'; at: number; sequence: number; partial?: true };
/** A paused recorded picture on screen whose lane is closed: what its canvas was drawn for, and from which stream. */
export type HeldStill = { readonly place: TilePlace; readonly profile: Profile; readonly partial: boolean };

/**
 * The stream to read a paused picture on screen again from, or null to leave it. Only a better picture takes its place:
 * one with the part of it the tile has come to show, or a clearly larger one, or main where `profile`, the stream chosen by
 * size, says so; never sub for main but for a part main can't be had for. The streams in `refused` were tried and gave none.
 */
export function betterStream(held: HeldStill, place: TilePlace, streams: GridArchiveStreams, profile: Profile, refused: readonly Profile[]): Profile | null {
  if (place.size.width <= 0 || place.size.height <= 0) return null;
  const lacking = held.partial || !partCovers(held.place.view, place.view);
  const larger = outgrown(held.place, place);
  const better = (stream: Profile) => lacking || (stream === 'main'
    ? larger || (held.profile === 'sub' && profile === 'main')
    : larger && held.profile === 'sub');
  const first = streams === 'sub-main' && held.profile === 'main' ? 'main' : profile;
  const order: Profile[] = streams === 'sub-main' ? [first, first === 'main' ? 'sub' : 'main'] : [profile];
  return order.find((stream) => !refused.includes(stream) && better(stream)) ?? null;
}

export type GridStill = GridFrame | { kind: 'missing' | 'unavailable' };

/** Scrubs and players share the grid's three archive decoder slots. */
export class GridArchive {
  private active = 0;
  private readonly waiting = new Map<() => void, number>();
  private readonly stillsAvailable = new Map<string, { hasAny: boolean; until: number }>();
  readonly timedStills: boolean;

  constructor(private readonly control: Control, private readonly info: Info, private readonly now: () => number) {
    this.timedStills = info.capabilities.includes('stills.timed');
  }

  async still(camera: string, at: number, signal: AbortSignal, preferTimed: boolean) {
    const timed = async () => {
      if (!this.timedStills || !await this.hasStills(camera, signal)) return null;
      const list = timedStillListFetcher(this.control, camera);
      const nearby = await list(Math.max(0, at - MAX_STILL_SEARCH_US), at + MAX_STILL_SEARCH_US + 1, signal);
      if (!nearby.ok || !nearby.hasAny || signal.aborted) return null;
      const reply = await timedStillFetcher(this.control, camera)(at, signal);
      return reply.ok ? reply : null;
    };
    const preview = async () => {
      if (signal.aborted || !this.info.capabilities.includes('analysis.v1')) return null;
      const ask = stillAsk(at, null);
      const times = await timesFetcher(this.control, camera)(Math.max(0, ask.loUs), ask.hiUs, 50, signal);
      const nearest = times.ok ? nearestStill(times.times, ask) : null;
      if (nearest === null || signal.aborted) return null;
      const reply = await stillFetcher(this.control, camera)(nearest, signal);
      return reply.ok ? reply : null;
    };
    return preferTimed ? await timed() ?? await preview() : await preview() ?? await timed();
  }

  async hasStills(camera: string, signal: AbortSignal): Promise<boolean> {
    const now = this.now();
    const cached = this.stillsAvailable.get(camera);
    if (cached && now < cached.until) return cached.hasAny;
    const result = await timedStillListFetcher(this.control, camera)(0, now + 1, signal);
    if (!result.ok || signal.aborted) return false;
    this.stillsAvailable.set(camera, { hasAny: result.hasAny, until: now + 30 * SEC_US });
    return result.hasAny;
  }

  /** The mirror gives retained bounds and the active run. Read exact intervals between those bounds, including gaps. */
  async coverage(camera: string, recording: Recording, signal: AbortSignal): Promise<Record<Profile, Range[]> | null> {
    const now = this.now();
    const runs: Record<Profile, Range[]> = { main: [], sub: [] };
    for (const stream of profiles) {
      const bounds = recording.kind === 'entry' ? recording.footage[stream] : null;
      const start_us = bounds?.earliest_us ?? Math.max(0, now - 30 * DAY_US);
      const end_us = recording.kind === 'unknown' ? now : bounds?.last_end_us ?? 0;
      if (start_us < end_us) {
        let cursor: string | null = null;
        do {
          const page = await this.control.coverage(camera, { stream, start_us, end_us }, { limit: 200, cursor }, signal);
          if (!page.ok) return null;
          runs[stream].push(...page.value.items);
          cursor = page.value.next_cursor ?? null;
        } while (cursor && !signal.aborted);
      }
      if (bounds?.recording_since_us != null) {
        runs[stream].push({ start_us: bounds.recording_since_us, end_us: Number.MAX_SAFE_INTEGER });
      }
    }
    return runs;
  }

  read(
    canvas: HTMLCanvasElement, camera: string, profile: Profile, time: () => number,
    playing: boolean, signal: AbortSignal, answer: (still: GridStill) => void,
    sample: (now: number, frames: number, misses: number) => void, place: () => TilePlace, startFrom?: GridFrame, priority = 0,
  ): GridRead {
    let open: ArchiveClient | null = null;
    /** The newest `place` sent to the lane: a still picture counts only once the canvas is drawn for it. */
    let placed = 0;
    const start = () => {
      signal.removeEventListener('abort', cancel);
      this.active++;
      const at = startFrom?.at ?? time();
      const range = laneRange(at, this.now(), this.info.limits.playback_max_duration_us);
      let lane: ArchiveClient;
      try {
        lane = new ArchiveClient(this.control, this.info, camera, profile, range, canvas,
          undefined, undefined, undefined, { scrubCard: true, tile: true, place: place() });
      } catch {
        this.done();
        answer({ kind: 'unavailable' });
        return;
      }
      open = lane;
      placed = 0;
      /** The still picture asked for, once it is on the canvas: however the read ends, it isn't lost. */
      let drawn: GridFrame | null = null;
      const finish = (still?: GridStill) => {
        open = null;
        clearTimeout(timeout);
        clearInterval(sync);
        signal.removeEventListener('abort', stop);
        lane.close((!playing && still?.kind === 'picture') || signal.reason === PICTURE_STAYS);
        this.done();
        if (still) answer(still);
      };
      const stop = () => finish();
      const giveUp = () => finish(drawn ? { ...drawn, partial: true } : { kind: 'unavailable' });
      const timeout = setTimeout(giveUp, SCRUB_TIMEOUT_MS);
      let displayed: number | null = null;
      let sought = performance.now();
      let frames = 0;
      let misses = 0;
      const sync = playing ? setInterval(() => {
        const target = time();
        const now = performance.now();
        if (displayed === null) return;
        if (target - displayed > SYNC_US) {
          misses++;
          if (now - sought >= 1000) {
            sought = now;
            lane.play(4, target);
          }
        }
        sample(now, frames, misses);
      }, 250) : undefined;
      signal.addEventListener('abort', stop, { once: true });
      lane.onStatus((status) => {
        const target = time();
        const gap = status.gaps.some(({ start_us, end_us }) => start_us <= target && target < end_us);
        const refused = status.refused?.asked === status.asked ? status.refused?.code ?? null : null;
        if (gap || refused === 'range_end' || refused === 'not_found' || status.error === 'ended') {
          finish({ kind: 'missing' });
        } else if (!playing && status.asked === at && status.displayed) {
          // Whatever the lane has gone on to (a hidden tab pauses it): it was opened for this one picture.
          drawn = { kind: 'picture', at: status.displayed.ptsUs, sequence: status.displayed.sequence };
          if (status.placed === placed) finish(drawn);
          else if (status.scaled === placed || status.phase === 'closed') giveUp();
        } else if (refused !== null || status.phase === 'closed') {
          giveUp();
        } else if (playing && status.displayed && status.displayed.ptsUs !== displayed) {
          displayed = status.displayed.ptsUs;
          frames++;
          clearTimeout(timeout);
          answer({ kind: 'picture', at: displayed, sequence: status.displayed.sequence });
        }
      });
      if (playing) lane.play(4, at, startFrom?.sequence);
      else lane.seek(at);
    };
    const cancel = () => { this.waiting.delete(start); };
    if (!signal.aborted) {
      this.waiting.set(start, priority);
      signal.addEventListener('abort', cancel, { once: true });
      this.drain();
    }
    return { place: (next) => { if (open) placed = open.place(next); } };
  }

  private done(): void {
    this.active--;
    this.drain();
  }

  private drain(): void {
    queueMicrotask(() => {
      if (this.active >= GRID_ARCHIVE_LIMIT) return;
      const next = [...this.waiting].sort((a, b) => b[1] - a[1])[0]?.[0];
      if (next && this.waiting.delete(next)) next();
    });
  }
}
