import { expect, it, vi } from 'vitest';
import type { Info } from '../src/lib/sw/api';
import type { Control } from '../src/lib/sw/control';
import { GridArchive, gridArchiveStreams, gridPlaybackTiles, gridRecordedProfile, gridRecordingNeighbours, gridRecordingStarts } from '../src/ui/grid-archive';
import { pictureBox } from '../src/ui/tile-picture';

it('reports which streams cover the time within the known recording bounds', () => {
  const recording = {
    kind: 'entry',
    footage: {
      main: { earliest_us: 100, last_end_us: 300, rewrites: 0 },
      sub: { earliest_us: 200, recording_since_us: 200, rewrites: 0 },
    },
  } as const;
  expect(gridArchiveStreams(recording, 99, 400)).toBe('none');
  expect(gridArchiveStreams(recording, 100, 400)).toBe('main');
  expect(gridArchiveStreams(recording, 250, 400)).toBe('sub-main');
  expect(gridArchiveStreams(recording, 350, 400)).toBe('sub');
  expect(gridArchiveStreams({ kind: 'none' }, 350, 400)).toBe('none');
  expect(gridArchiveStreams({ kind: 'unknown' }, 350, 400)).toBe('sub-main');
});

it('uses exact coverage to choose three players in grid order and skips recording starts in the wrong direction', () => {
  const coverage = new Map([
    ['a', { main: [{ start_us: 10, end_us: 20 }], sub: [{ start_us: 11, end_us: 18 }] }],
    ['b', { main: [{ start_us: 12, end_us: 22 }], sub: [] }],
    ['c', { main: [], sub: [{ start_us: 12, end_us: 22 }] }],
    ['d', { main: [{ start_us: 15, end_us: 19 }], sub: [] }],
  ]);
  expect([...gridPlaybackTiles(coverage, 16)]).toEqual(['a', 'b', 'c']);
  expect([...gridPlaybackTiles(coverage, 20)]).toEqual(['b', 'c']);
  expect(gridRecordingNeighbours(gridRecordingStarts(coverage), 10)).toEqual({ previous: null, next: 12 });
  expect(gridRecordingNeighbours(gridRecordingStarts(coverage), 12)).toEqual({ previous: 10, next: 15 });
  expect(gridRecordingNeighbours(gridRecordingStarts(coverage), 15)).toEqual({ previous: 12, next: null });
});

it('chooses between recorded profiles with the live size and pressure rule', () => {
  const big = { width: 900, height: 600 };
  const small = { width: 320, height: 240 };
  const sub = { width: 640, height: 480 };
  expect(gridRecordedProfile('sub-main', big, sub, false)).toBe('main');
  expect(gridRecordedProfile('sub-main', small, sub, false)).toBe('sub');
  expect(gridRecordedProfile('sub', big, sub, false)).toBe('sub');
  expect(gridRecordedProfile('sub-main', big, sub, true)).toBe('sub');
  expect(gridRecordedProfile('main', small, sub, true)).toBe('main');
  expect(gridRecordedProfile('none', big, sub, false)).toBeUndefined();
});

it('prefers the full-size timed still on a large tile and the nearest preview on a small tile', async () => {
  const timestamp = 100_000_000;
  const timedStillNearest = vi.fn(async () => new Response('full size', { headers: { 'X-Still-Us': String(timestamp - 12) } }));
  const pictureAt = vi.fn(async (_id: string, at: number) => new Response('preview', { headers: { 'X-Picture-Us': String(at) } }));
  const control = {
    timedStillNearest,
    pictureAt,
    timedStills: async () => ({ ok: true, value: { items: [{}] } }),
    pictureTimes: async () => ({ ok: true, value: { times_us: [timestamp - 2, timestamp + 1] } }),
  } as unknown as Control;
  const archive = new GridArchive(control, { capabilities: ['stills.timed', 'analysis.v1'] } as Info, () => timestamp + 900);
  const signal = new AbortController().signal;
  expect((await archive.still('camera', timestamp, signal, true))?.pictureUs).toBe(timestamp - 12);
  expect(pictureAt).not.toHaveBeenCalled();
  expect((await archive.still('camera', timestamp, signal, false))?.pictureUs).toBe(timestamp + 1);
  expect(timedStillNearest).toHaveBeenCalledTimes(1);
});

it.each([true, false])('frames a 4:3 still and 16:9 video at the main stream proportions with Fill %s', (fill) => {
  const box = pictureBox(600, 420, { cs: 1, rs: 1 }, null, 16 / 9, fill ? 0 : 1);
  expect(box.width / box.height).toBeCloseTo(16 / 9);
  if (fill) expect(box.height).toBe(420);
  else expect(box.width).toBe(600);
});
