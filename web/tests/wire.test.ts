import { expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { checkLane, decodeRecord, WireError } from '../src/lib/sw/wire';

const bytes = (name: string) => new Uint8Array(readFileSync(new URL(`./vectors/${name}.bin`, import.meta.url)));
const vectors = ['timing', 'picture', 'key-only', 'delta-live', 'reset-hevc', 'tracks', 'tentative', 'still', 'sound-aac', 'sound-ulaw', 'sound-end'];

it.each(vectors)('reads the Rust %s vector whole, and nothing cut short', (name) => {
  const binary = bytes(name);
  expect(() => decodeRecord(binary)).not.toThrow();
  for (let cut = 0; cut < binary.length; cut++) expect(() => decodeRecord(binary.subarray(0, cut))).toThrow(WireError);
});

it('preserves big-endian values, borrowed configs, and all track operations', () => {
  expect(decodeRecord(bytes('timing'))).toEqual({ lane: 1, epoch: 7, payload: { kind: 'timing', periodUs: 100_000, delayUs: 120_000 } });
  const input = bytes('picture');
  const { payload } = decodeRecord(input);
  expect(payload).toMatchObject({ sequence: 123, ptsUs: 1_800_000_000_000_000, captureUs: 1_799_999_999_998_000,
    ageUs: 25_600_000, reset: true, key: true, still: true, codec: 'avc' });
  if (payload.kind !== 'picture') throw new Error('Expected picture');
  expect(payload.config.buffer).toBe(input.buffer);
  expect(payload.data.buffer).toBe(input.buffer);
  const track = decodeRecord(bytes('tracks')).payload;
  if (track.kind !== 'tracks') throw new Error('Expected tracks');
  expect(track.entries.map(({ op }) => op)).toEqual(['measured', 'handover', 'predicted', 'end']);
});

it('rejects malformed headers, discriminants, unsafe integers and lane negotiation', () => {
  for (const [index, value] of [[0, 255], [4, 1], [5, 5], [7, 0], [11, 0], [12, 32], [60, 64], [61, 3]]) {
    const data = bytes('picture');
    data[index] = value;
    expect(() => decodeRecord(data)).toThrow(WireError);
  }
  const binding = { lane: 4, camera_id: 'test', stream: 'sub', codecs: ['avc'], tracks: true, source: { kind: 'live' } } as const;
  const lane = { ...binding, codecs: [...binding.codecs] };
  expect(() => checkLane(decodeRecord(bytes('tentative')), lane)).toThrow(WireError);
  expect(() => checkLane(decodeRecord(bytes('delta-live')), lane)).toThrow(WireError);
  expect(() => checkLane(decodeRecord(bytes('tentative')), { ...lane, tentative: true })).not.toThrow();
  // Operation 6, still, only on a lane that asked for it (analysis.still).
  expect(() => checkLane(decodeRecord(bytes('still')), lane)).toThrow(WireError);
  expect(() => checkLane(decodeRecord(bytes('still')), { ...lane, tentative: true })).toThrow(WireError);
  expect(() => checkLane(decodeRecord(bytes('still')), { ...lane, still: true })).not.toThrow();
});

it('refuses operation 6 anywhere but right after a measured sample of its own track in the same record', () => {
  // The server never splits a sample from its operation 6, so a record that does is a broken lane.
  const lane = { lane: 2, camera_id: 'test', stream: 'sub', codecs: ['avc'], tracks: true, still: true, source: { kind: 'recorded', range: { start_us: 0, end_us: 60_000_000 } } } as const;
  const golden = decodeRecord(bytes('still'));
  if (golden.payload.kind !== 'tracks') throw new Error('Expected tracks');
  const [measured, still] = golden.payload.entries;
  const other = { ...measured, id: '00000000-0000-4000-8000-000000000099' };
  const end = { op: 'end' as const, id: measured.id };
  const record = (entries: typeof golden.payload.entries) => ({ ...golden, payload: { ...golden.payload, entries } });
  const lanes = { ...lane, codecs: [...lane.codecs] };
  for (const entries of [[still], [still, measured], [measured, other, still], [measured, end, still], [measured, still, still]]) {
    expect(() => checkLane(record(entries), lanes), JSON.stringify(entries.map(({ op }) => op))).toThrow(WireError);
  }
  expect(() => checkLane(record([other, measured, still]), lanes)).not.toThrow();
});

it('decodes operation 6, still, after the sample it speaks for (the Rust still vector)', () => {
  const { lane, epoch, payload } = decodeRecord(bytes('still'));
  expect({ lane, epoch }).toEqual({ lane: 2, epoch: 5 });
  if (payload.kind !== 'tracks') throw new Error('Expected tracks');
  const id = '00000000-0000-4000-8000-000000000011';
  expect(payload.sampleUs).toBe(1_800_000_000_000_000);
  expect(payload.entries).toEqual([
    { op: 'measured', id, box: { classCode: 2, confidence: 51000 / 65535, x: 30000 / 65535, y: 40000 / 65535, width: 8000 / 65535, height: 6000 / 65535 } },
    { op: 'still', id },
  ]);
});

it('reads the Rust sound vectors, only for a lane that asked', () => {
  const aac = decodeRecord(bytes('sound-aac'));
  expect(aac).toMatchObject({ lane: 3, epoch: 5, payload: { kind: 'sound', end: false, sequence: 7, ptsUs: 1_800_000_000_064_000,
    durationUs: 64_000, reset: true, codec: 'aac', channels: 1, rate: 16_000 } });
  if (aac.payload.kind !== 'sound' || aac.payload.end) throw new Error('Expected a block');
  expect([...aac.payload.config]).toEqual([0x14, 0x08]);
  expect([...aac.payload.data]).toEqual([0x01, 0x40, 0x20, 0x07]);
  expect(decodeRecord(bytes('sound-ulaw')).payload).toMatchObject({ sequence: 8, durationUs: 500, reset: false, codec: 'ulaw', rate: 8_000 });
  expect(decodeRecord(bytes('sound-end')).payload).toEqual({ kind: 'sound', end: true, sequence: 9, ptsUs: 1_800_000_000_192_000 });
  const lane = { lane: 3, camera_id: 'test', stream: 'main' as const, codecs: ['avc' as const], tracks: true, still: true, tentative: true, source: { kind: 'live' as const } };
  expect(() => checkLane(aac, lane)).toThrow(WireError);
  expect(() => checkLane(aac, { ...lane, sound: true })).not.toThrow();
  for (const [index, value] of [[32, 0], [32, 3], [32, 4], [33, 5], [34, 3], [35, 1], [43, 0], [43, 6]]) {
    const data = bytes('sound-aac');
    data[index] = value;
    expect(() => decodeRecord(data), `${index}`).toThrow(WireError);
  }
});
