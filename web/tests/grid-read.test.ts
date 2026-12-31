import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Info } from '../src/lib/sw/api';
import type { Control } from '../src/lib/sw/control';
import type { TilePlace } from '../src/lib/sw/decoder';
import type { PlaybackStatus } from '../src/lib/sw/playback';
import { betterStream, GridArchive, PICTURE_STAYS, type GridStill, type HeldStill } from '../src/ui/grid-archive';
import { ASPECT } from '../src/ui/grid';
import { pictureBox, shownPart, tilePlace } from '../src/ui/tile-picture';

const lanes = vi.hoisted(() => [] as { status(next: object): void; place: ReturnType<typeof vi.fn>; close: ReturnType<typeof vi.fn> }[]);
vi.mock('../src/lib/sw/archive', () => ({
  ArchiveClient: class {
    private listener?: (status: object) => void;
    private serial = 0;
    seek = vi.fn();
    play = vi.fn();
    place = vi.fn(() => ++this.serial);
    close = vi.fn();
    constructor() { lanes.push(this); }
    onStatus(listener: (status: object) => void) { this.listener = listener; }
    status(next: object) { this.listener?.(next); }
  },
}));

const at = (w: number, h: number, ratio = 1): TilePlace => {
  const picture = pictureBox(w, h, { cs: 1, rs: 1 }, null, ASPECT, 0);
  return tilePlace(picture, shownPart(picture, w, h), ratio);
};

describe('how the read of a paused recorded picture ends', () => {
  beforeEach(() => { vi.useFakeTimers(); lanes.length = 0; });
  afterEach(() => { vi.useRealTimers(); });

  const TIME = 5_000_000;
  const status = (next: Partial<PlaybackStatus>) => ({ phase: 'paused', asked: TIME, gaps: [], displayed: null, error: '', ...next });
  const displayed = { ptsUs: TIME - 100, sequence: 7 } as PlaybackStatus['displayed'];
  async function read(playing = false) {
    const archive = new GridArchive({} as Control, { capabilities: [], limits: { playback_max_duration_us: 60_000_000 } } as unknown as Info, () => 90_000_000);
    const answers: GridStill[] = [];
    const abort = new AbortController();
    const reading = archive.read({} as HTMLCanvasElement, 'camera', 'sub', () => TIME, playing, abort.signal, (still) => answers.push(still), () => {}, () => at(480, 270));
    await vi.advanceTimersByTimeAsync(0);
    return { answers, abort, reading, lane: lanes[0] };
  }

  it('ends with the picture once it is drawn for the newest place, and keeps the canvas', async () => {
    const { answers, reading, lane } = await read();
    reading.place(at(300, 270));
    lane.status(status({ displayed, placed: 0 }));
    expect(answers).toEqual([]);
    lane.status(status({ displayed, placed: 1 }));
    expect(answers).toEqual([{ kind: 'picture', at: TIME - 100, sequence: 7 }]);
    expect(lane.close).toHaveBeenCalledExactlyOnceWith(true);
  });

  it('has its time limit until it ends, and then answers with the picture on the canvas, to be read again', async () => {
    const { answers, reading, lane } = await read();
    reading.place(at(300, 270));
    lane.status(status({ displayed, placed: 0 }));
    await vi.advanceTimersByTimeAsync(8_000);
    expect(answers).toEqual([{ kind: 'picture', at: TIME - 100, sequence: 7, partial: true }]);
    expect(lane.close).toHaveBeenCalledExactlyOnceWith(true);
  });

  it('ends with the picture in a tab hidden before the page heard of it', async () => {
    const { answers, lane } = await read();
    lane.status(status({ displayed, placed: 0, phase: 'positioning' }));
    expect(answers).toEqual([{ kind: 'picture', at: TIME - 100, sequence: 7 }]);
  });

  it('answers with the picture on the canvas when the lane closes under it, or its frame was gone for the newest place', async () => {
    const closed = await read();
    closed.reading.place(at(300, 270));
    closed.lane.status(status({ displayed, placed: 0 }));
    closed.lane.status(status({ displayed, placed: 0, phase: 'closed' }));
    expect(closed.answers).toMatchObject([{ kind: 'picture', partial: true }]);
    lanes.length = 0;
    const gone = await read();
    gone.reading.place(at(300, 270));
    gone.lane.status(status({ displayed, placed: 0, scaled: 1 }));
    expect(gone.answers).toMatchObject([{ kind: 'picture', partial: true }]);
  });

  it('keeps no canvas of a read given up, failed or without a picture, and that of a player whose last picture stays', async () => {
    const given = await read();
    given.abort.abort();
    expect(given.lane.close).toHaveBeenCalledExactlyOnceWith(false);
    lanes.length = 0;
    const late = await read();
    await vi.advanceTimersByTimeAsync(8_000);
    expect(late.answers).toEqual([{ kind: 'unavailable' }]);
    expect(late.lane.close).toHaveBeenCalledExactlyOnceWith(false);
    lanes.length = 0;
    const player = await read(true);
    player.abort.abort(PICTURE_STAYS);
    expect(player.lane.close).toHaveBeenCalledExactlyOnceWith(true);
  });
});

describe('the stream a paused picture on screen is read again from', () => {
  const held = (place: TilePlace, profile: 'main' | 'sub', partial = false): HeldStill => ({ place, profile, partial });
  const tile = at(480, 270);

  it('is none for the same place, a smaller tile or a small step, whatever stream the size asks for', () => {
    for (const place of [tile, at(240, 135), at(400, 270), at(580, 326)]) {
      expect(betterStream(held(tile, 'main'), place, 'sub-main', 'sub', [])).toBeNull();
      expect(betterStream(held(tile, 'main'), place, 'sub-main', 'main', [])).toBeNull();
      expect(betterStream(held(tile, 'sub'), place, 'sub-main', 'sub', [])).toBeNull();
    }
    expect(betterStream(held(tile, 'main'), at(240, 135), 'sub', 'sub', [])).toBeNull();
  });

  it('is main where the size has come to ask for it, once', () => {
    expect(betterStream(held(tile, 'sub'), at(580, 326), 'sub-main', 'main', [])).toBe('main');
    expect(betterStream(held(tile, 'sub'), at(580, 326), 'sub-main', 'main', ['main'])).toBeNull();
  });

  it('is the chosen one for a clearly larger picture and then the other, but never sub for main', () => {
    const larger = at(640, 360);
    expect(betterStream(held(tile, 'sub'), larger, 'sub-main', 'main', [])).toBe('main');
    expect(betterStream(held(tile, 'sub'), larger, 'sub-main', 'main', ['main'])).toBe('sub');
    expect(betterStream(held(tile, 'sub'), larger, 'sub-main', 'main', ['main', 'sub'])).toBeNull();
    expect(betterStream(held(tile, 'main'), larger, 'sub-main', 'main', ['main'])).toBeNull();
    expect(betterStream(held(tile, 'main'), larger, 'sub', 'sub', [])).toBeNull();
  });

  it('is main and then sub for a part the canvas doesn’t hold, or one it may not hold', () => {
    const strip = at(200, 270);
    expect(betterStream(held(strip, 'main'), tile, 'sub-main', 'sub', [])).toBe('main');
    expect(betterStream(held(strip, 'main'), tile, 'sub-main', 'sub', ['main'])).toBe('sub');
    expect(betterStream(held(strip, 'main'), tile, 'sub-main', 'sub', ['main', 'sub'])).toBeNull();
    expect(betterStream(held(strip, 'main'), tile, 'sub', 'sub', [])).toBe('sub');
    expect(betterStream(held(tile, 'sub', true), tile, 'sub-main', 'sub', [])).toBe('sub');
  });

  it('is none for a tile of no size', () => {
    expect(betterStream(held(tile, 'sub', true), at(0, 0), 'sub-main', 'sub', [])).toBeNull();
  });
});
