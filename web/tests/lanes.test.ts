import { expect, it } from 'vitest';
import type { Lane } from '../src/lib/sw/api';
import { LaneTable } from '../src/lib/sw/media';

const lane = (number: number, camera_id: string): Lane => ({
  lane: number, camera_id, stream: 'sub', source: { kind: 'live' }, codecs: ['avc'], tracks: false,
});

it('keeps a racing closed lane retired until the accepted omission', () => {
  const table = new LaneTable();
  const a = lane(1, 'A');
  const b = lane(2, 'B');
  const c = lane(1, 'C');
  table.accept([a]);
  expect(table.get(1)).toEqual(a);
  table.retire(1);
  table.accept([a, b]);
  expect(table.get(1)).toBeUndefined();
  expect(table.get(2)).toEqual(b);
  table.accept([b]);
  table.accept([c, b]);
  expect(table.get(1)).toEqual(c);
});
