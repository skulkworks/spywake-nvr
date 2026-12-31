import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import info from '../../crates/sw-api/fixtures/info.json';
import type { TrackClass } from '../src/lib/sw/api';
import { Overlays, setStillTracks, setTrackClasses } from '../src/lib/sw/overlays';
import type { DrawnBox } from '../src/lib/sw/overlays';
import { decodeRecord } from '../src/lib/sw/wire';
import type { Box, Tracks, TrackOp } from '../src/lib/sw/wire';
import { estimatePeriod, handoffFloor } from '../src/lib/sw/live-scheduler';

const MS = 1_000;
const SEC = 1_000_000;
const T = 1_800_000_000_000_000;

afterEach(() => { setStillTracks([]); setTrackClasses(undefined); });

const box = (x: number, y = 0.4, classCode = 1, width = 0.1, height = 0.2): Box => ({ classCode, confidence: 0.9, x, y, width, height });
const measured = (id: string, b: Box): TrackOp => ({ op: 'measured', id, box: b });

function model() {
  const overlays = new Overlays();
  const push = (at: number, ...entries: TrackOp[]) => overlays.push({ kind: 'tracks', sampleUs: T + at, entries });
  const at = (pts: number) => overlays.at(T + pts);
  const one = (pts: number) => {
    const boxes = at(pts);
    expect(boxes.length).toBeLessThanOrEqual(1);
    return boxes[0] as DrawnBox | undefined;
  };
  return { overlays, push, at, one };
}

/** A track moving right by 0.01 every 100 ms from `from` to `to` (both in µs after T). */
function walk(push: ReturnType<typeof model>['push'], id: string, from: number, to: number, classCode = 1) {
  for (let t = from; t <= to; t += 100 * MS) push(t, measured(id, box(0.1 + (t - from) / (100 * MS) * 0.01, 0.4, classCode)));
}

describe('golden Tracks vector', () => {
  const record = decodeRecord(new Uint8Array(readFileSync(new URL('./vectors/tracks.bin', import.meta.url))));
  const tracks = record.payload as Tracks;

  it('measures, hands over, predicts and ends in one record: the box stays with its identity and fades where measured', () => {
    expect(tracks.entries.map(({ op }) => op)).toEqual(['measured', 'handover', 'predicted', 'end']);
    const first = tracks.entries[0] as Extract<TrackOp, { box: Box }>;
    const overlays = new Overlays();
    overlays.push(tracks);
    const [shown] = overlays.at(tracks.sampleUs);
    expect(shown).toMatchObject({
      identity: '00000000-0000-4000-8000-00000000000e', trackId: '00000000-0000-4000-8000-00000000000f',
      x: first.box.x, y: first.box.y, width: first.box.width, height: first.box.height,
      status: 'measured', dashed: false, still: false, opacity: 1, number: 1, classCode: 1, parent: 1, className: 'person',
    });
    expect(overlays.at(tracks.sampleUs + 100 * MS)[0].opacity).toBeCloseTo(0.5);
    expect(overlays.at(tracks.sampleUs + 200 * MS)).toEqual([]);
    expect(overlays.at(tracks.sampleUs - 1)).toEqual([]);
  });
});

describe('where a box is and how sure', () => {
  it('draws a measured box at its sample, solid', () => {
    const { push, one } = model();
    push(0, measured('a', box(0.2)));
    expect(one(0)).toMatchObject({ x: 0.2, status: 'measured', dashed: false, opacity: 1 });
    expect(one(-1)).toBeUndefined();
  });

  it('interpolates between the measured samples around the picture', () => {
    const { push, one } = model();
    push(0, measured('a', box(0.1)));
    push(100 * MS, measured('a', box(0.3, 0.6)));
    const b = one(25 * MS)!;
    expect(b.x).toBeCloseTo(0.15);
    expect(b.y).toBeCloseTo(0.45);
    expect(b).toMatchObject({ status: 'measured', dashed: false, measuredUs: T });
    expect(one(75 * MS)!.measuredUs).toBe(T + 100 * MS);
  });

  it('fits a line past the newest measured sample: solid to 400 ms, dashed to 600 ms, then none', () => {
    const { push, one } = model();
    walk(push, 'a', 0, SEC);
    const last = 0.1 + 0.1;
    const solid = one(SEC + 100 * MS)!;
    expect(solid).toMatchObject({ status: 'estimated', dashed: false, measuredUs: T + SEC });
    expect(solid.x).toBeGreaterThan(last + 0.005);
    expect(solid.x).toBeLessThan(last + 0.015);
    expect(one(SEC + 400 * MS)).toMatchObject({ status: 'estimated', dashed: false });
    expect(one(SEC + 401 * MS)).toMatchObject({ status: 'estimated', dashed: true });
    // Its slope fades out over 300 ms, so the estimate stops moving rather than running away.
    expect(one(SEC + 400 * MS)!.x).toBeCloseTo(one(SEC + 600 * MS)!.x, 6);
    expect(one(SEC + 600 * MS)).toMatchObject({ dashed: true });
    expect(one(SEC + 601 * MS)).toBeUndefined();
  });

  // The server looks at something it knows every 300 ms.
  it('never dashes a box measured every 300 ms, shown a tenth of a second before its next sample is here', () => {
    const { push, one } = model();
    for (let t = 0; t <= 3000; t += 300) push(t * MS, measured('a', box(0.1 + t / 30_000)));
    for (let t = 0; t <= 3400; t += 33) expect(one(t * MS), `${t} ms`).toMatchObject({ dashed: false });
  });

  it('draws an operation 2 predicted sample as estimated and dashed', () => {
    const { push, one } = model();
    push(0, measured('a', box(0.1)));
    push(100 * MS, { op: 'predicted', id: 'a', box: box(0.12) });
    expect(one(100 * MS)).toMatchObject({ status: 'estimated', dashed: true, measuredUs: T });
    // Before the predicted sample's time, an ordinary estimate 50 ms past the measured one.
    expect(one(50 * MS)).toMatchObject({ status: 'estimated', dashed: false });
    expect(one(601 * MS)).toBeUndefined();
  });

  it('places an operation 2 box on the line through the measured and the predicted sample, damped like any estimate', () => {
    const { push, one } = model();
    push(0, measured('a', box(0.1)));
    push(100 * MS, { op: 'predicted', id: 'a', box: box(0.12) });
    // 0.02 over 100 ms, travelled for 100 ms with the slope fading out over 300 ms: 0.02 × (1 − 0.1 / 0.6).
    expect(one(100 * MS)!.x).toBeCloseTo(0.1 + 0.02 * (1 - 0.1 / 0.6), 6);
    expect(one(100 * MS)!.y).toBeCloseTo(0.4, 6);
  });

  it('draws a track with only predicted samples as a dashed estimate at the newest one, for 600 ms', () => {
    const { push, one } = model();
    push(0, { op: 'predicted', id: 'p', box: box(0.4) });
    push(100 * MS, { op: 'predicted', id: 'p', box: box(0.45) });
    expect(one(50 * MS)).toMatchObject({ status: 'estimated', dashed: true, x: 0.4, measuredUs: T });
    expect(one(300 * MS)).toMatchObject({ status: 'estimated', dashed: true, x: 0.45, measuredUs: T + 100 * MS });
    expect(one(700 * MS)).toBeDefined();
    expect(one(700 * MS + 1)).toBeUndefined();
  });

  it('between samples far apart, is measured near either, dashed to 600 ms from both, and not drawn in between', () => {
    const { push, one } = model();
    push(0, measured('a', box(0.1)));
    push(2 * SEC, measured('a', box(0.3)));
    expect(one(200 * MS)).toMatchObject({ status: 'measured', dashed: false });
    expect(one(500 * MS)).toMatchObject({ status: 'estimated', dashed: true, measuredUs: T });
    expect(one(500 * MS)!.x).toBeCloseTo(0.15);
    expect(one(SEC)).toBeUndefined();
    expect(one(1.5 * SEC)).toMatchObject({ status: 'estimated', dashed: true, measuredUs: T + 2 * SEC });
    expect(one(1.8 * SEC)).toMatchObject({ status: 'measured' });
  });

  it('ends at operation 3 with a 200 ms fade at the last measured box, never drifting on', () => {
    const { push, one } = model();
    walk(push, 'a', 0, SEC);
    push(SEC + 150 * MS, { op: 'end', id: 'a' });
    expect(one(SEC + 140 * MS)).toMatchObject({ status: 'estimated', opacity: 1 });
    const ending = one(SEC + 150 * MS)!;
    expect(ending).toMatchObject({ status: 'measured', dashed: false, opacity: 1 });
    expect(ending.x).toBeCloseTo(0.2);
    expect(one(SEC + 250 * MS)!.opacity).toBeCloseTo(0.5);
    expect(one(SEC + 250 * MS)!.x).toBeCloseTo(0.2);
    expect(one(SEC + 350 * MS)).toBeUndefined();
  });

  it('does no work at a picture after an ended track has faded out', () => {
    const { push, at } = model();
    walk(push, 'a', 0, SEC);
    push(SEC, { op: 'end', id: 'a' });
    const still = vi.spyOn(Overlays.prototype as unknown as { still: () => boolean }, 'still');
    try {
      expect(at(SEC + 100 * MS)).toHaveLength(1);
      expect(still).toHaveBeenCalledTimes(1);
      still.mockClear();
      expect(at(SEC + 200 * MS)).toEqual([]);
      expect(at(5 * SEC)).toEqual([]);
      expect(still).not.toHaveBeenCalled();
      // A step back to before its end still finds it.
      expect(at(SEC)).toHaveLength(1);
    } finally {
      still.mockRestore();
    }
  });

  it('does not bring back at its end a box already gone 600 ms after its last sample', () => {
    const { push, one } = model();
    walk(push, 'a', 0, SEC);
    push(2 * SEC, { op: 'end', id: 'a' });
    expect(one(SEC + 700 * MS)).toBeUndefined();
    expect(one(2 * SEC)).toBeUndefined();
    expect(one(2 * SEC + 100 * MS)).toBeUndefined();
  });

  it('drops a moving track 600 ms after its last sample', () => {
    const { push, one } = model();
    walk(push, 'a', 0, 3 * SEC);
    expect(one(3 * SEC + 600 * MS)).toBeDefined();
    expect(one(3 * SEC + 600 * MS + 1)).toBeUndefined();
    expect(one(10 * SEC)).toBeUndefined();
  });

  it('fades in over 120 ms when a track appears after the first picture, and not when it was there before', () => {
    const { push, one, at } = model();
    push(0, measured('a', box(0.1)));
    expect(one(0)!.opacity).toBe(1);
    push(100 * MS, measured('a', box(0.1)), measured('b', box(0.6)));
    const appearing = () => at(160 * MS).find(({ identity }) => identity === 'b')!;
    expect(at(100 * MS).map(({ identity }) => identity)).toEqual(['a']);
    expect(appearing().opacity).toBeCloseTo(0.5);
    expect(at(220 * MS).find(({ identity }) => identity === 'b')!.opacity).toBe(1);
  });

  it('draws a track that appears after the first picture at full strength on a still picture, and keeps its fade-out', () => {
    const { overlays, push, at } = model();
    // The first picture asked for has no box: the track's samples come after it (a recorded picture painted before
    // its stored boxes arrived, then held, stepped or sought within the epoch).
    expect(at(0)).toEqual([]);
    push(100 * MS, measured('b', box(0.6)));
    push(200 * MS, measured('b', box(0.6)), { op: 'end', id: 'b' });
    const still = (pts: number) => overlays.at(T + pts, 9 / 16, false);
    // Playing, it fades in from nothing at its first sample.
    expect(at(100 * MS)).toEqual([]);
    expect(at(160 * MS)[0].opacity).toBeCloseTo(0.5);
    // Still, it is there at full strength from its first sample.
    expect(still(100 * MS)).toMatchObject([{ identity: 'b', status: 'measured', opacity: 1 }]);
    expect(still(160 * MS)[0].opacity).toBe(1);
    // Its end fades the same either way: the box is past its track's end.
    expect(still(300 * MS)[0].opacity).toBeCloseTo(0.5);
    expect(still(400 * MS)).toEqual([]);
  });
});

describe('identity across handovers and resets', () => {
  it('hands over with operation 4 keeping identity and number, also when stepping back over the handover', () => {
    const { push, one } = model();
    push(0, measured('a', box(0.1)));
    push(100 * MS, measured('a', box(0.2)));
    push(200 * MS, { op: 'handover', id: 'a', next: 'b' }, measured('b', box(0.3)));
    push(300 * MS, measured('b', box(0.4)));
    const after = one(250 * MS)!;
    expect(after).toMatchObject({ identity: 'a', trackId: 'b', number: 1, status: 'measured' });
    expect(after.x).toBeCloseTo(0.35);
    // A step back to a picture before the handover: the predecessor's samples and ID are still there.
    const before = one(150 * MS)!;
    expect(before).toMatchObject({ identity: 'a', trackId: 'a', number: 1 });
    expect(before.x).toBeCloseTo(0.25);
    push(400 * MS, { op: 'end', id: 'a' });
    expect(one(400 * MS)).toMatchObject({ trackId: 'b', opacity: 1 });
    push(400 * MS, { op: 'end', id: 'b' });
    expect(one(400 * MS)).toMatchObject({ trackId: 'b', opacity: 1 });
    expect(one(600 * MS)).toBeUndefined();
  });

  it('joins a successor whose samples came before the handover to the history it continues', () => {
    const { push, at } = model();
    push(0, measured('a', box(0.1)));
    push(100 * MS, measured('b', box(0.2)));
    push(100 * MS, { op: 'handover', id: 'a', next: 'b' });
    expect(at(50 * MS)).toEqual([expect.objectContaining({ identity: 'a', trackId: 'a', status: 'measured' })]);
    expect(at(100 * MS)).toEqual([expect.objectContaining({ identity: 'a', trackId: 'b' })]);
  });

  it('carries the end of a successor that ended before its handover came', () => {
    const { push, at, one } = model();
    push(0, measured('a', box(0.1)));
    push(100 * MS, measured('b', box(0.2)));
    push(200 * MS, { op: 'end', id: 'b' });
    push(100 * MS, { op: 'handover', id: 'a', next: 'b' });
    expect(one(300 * MS)).toMatchObject({ identity: 'a', trackId: 'b', opacity: 0.5 });
    expect(at(500 * MS)).toEqual([]);
  });

  it('takes over every ID of a successor that handed over again before its own handover came', () => {
    const { push, one } = model();
    push(0, measured('a', box(0.1)));
    push(100 * MS, measured('b', box(0.2)));
    push(200 * MS, { op: 'handover', id: 'b', next: 'c' }, measured('c', box(0.3)));
    push(100 * MS, { op: 'handover', id: 'a', next: 'b' });
    push(300 * MS, measured('c', box(0.4)));
    expect(one(50 * MS)).toMatchObject({ identity: 'a', trackId: 'a' });
    expect(one(150 * MS)).toMatchObject({ identity: 'a', trackId: 'b' });
    const last = one(300 * MS)!;
    expect(last).toMatchObject({ identity: 'a', trackId: 'c', status: 'measured' });
    expect(last.x).toBeCloseTo(0.4);
  });

  it('clears every track at an epoch or reset', () => {
    const { overlays, push, at } = model();
    push(0, measured('a', box(0.1)));
    expect(at(0)).toHaveLength(1);
    overlays.clear();
    expect(at(0)).toEqual([]);
    expect(overlays.size).toBe(0);
    push(0, measured('c', box(0.1)));
    expect(at(0)[0]).toMatchObject({ number: 1, opacity: 1 });
  });

  it('keeps late records older than the last painted picture in the history', () => {
    const { push, at } = model();
    push(0, measured('a', box(0.1)));
    expect(at(SEC)).toEqual([]);
    // A seed or stored samples arriving after their picture: the same picture, painted again, has them.
    push(900 * MS, measured('b', box(0.5)));
    push(SEC, measured('b', box(0.6)));
    const late = at(SEC);
    expect(late).toEqual([expect.objectContaining({ identity: 'b', status: 'measured', opacity: 1 })]);
    expect(late[0].x).toBeCloseTo(0.6);
    expect(at(950 * MS)[0].x).toBeCloseTo(0.55);
  });

  it('takes a sample sent again (same track and time) as the one it holds', () => {
    // The review's fit: observations at 0.10 and 0.20, 200 ms apart, and a picture 50 ms after the last.
    const once = model();
    once.push(0, measured('a', box(0.1)));
    once.push(200 * MS, measured('a', box(0.2)));
    const thrice = model();
    thrice.push(0, measured('a', box(0.1)));
    for (let i = 0; i < 3; i++) thrice.push(200 * MS, measured('a', box(0.2)));
    expect(once.one(250 * MS)!.x).toBeCloseTo(0.2229, 3);
    expect(thrice.one(250 * MS)!.x).toBeCloseTo(0.2229, 3);
    // A copy that differs replaces the one held rather than standing beside it.
    thrice.push(200 * MS, measured('a', box(0.3)));
    expect(thrice.one(200 * MS)!.x).toBeCloseTo(0.3);
  });

  it('keeps no box of a track withdrawn by an operation 3 before its samples', () => {
    const { push, at } = model();
    push(2_800 * MS, measured('runner', box(0.3)));
    push(3 * SEC, measured('walker', box(0.6)));
    expect(at(3 * SEC).map(({ identity }) => identity).sort()).toEqual(['runner', 'walker']);
    // The held picture's refresh no longer finds it: withdrawn just before its oldest sample sent.
    push(2_800 * MS - 1, { op: 'end', id: 'runner' });
    expect(at(3 * SEC).map(({ identity }) => identity)).toEqual(['walker']);
    expect(at(2_800 * MS).map(({ identity }) => identity)).toEqual([]);
  });

  it('merges a sample that comes after later ones of its own and other tracks, for a held picture', () => {
    const { push, at } = model();
    // A held picture at 1.5 s: the walker's samples came first, then a still car's last sample at 1.2 s, stored late
    // with its end, and a walker sample the store took in late.
    push(SEC, measured('walker', box(0.1)));
    push(1_500 * MS, measured('walker', box(0.6)));
    push(0, measured('car', box(0.8, 0.1)));
    push(1_200 * MS, measured('car', box(0.8, 0.1)));
    push(1_300 * MS, { op: 'end', id: 'car' });
    push(1_400 * MS, measured('walker', box(0.4)));
    const held = at(1_250 * MS);
    expect(held.map(({ identity }) => identity).sort()).toEqual(['car', 'walker']);
    // Between 1 s and the late 1.4 s sample (without it, between 1 s and 1.5 s: 0.35).
    expect(held.find(({ identity }) => identity === 'walker')!.x).toBeCloseTo(0.2875);
    expect(at(1_450 * MS).find(({ identity }) => identity === 'walker')!.x).toBeCloseTo(0.5);
  });
});

describe('the rule against overlapping estimates (IoU 0.30, same parent class)', () => {
  it('hides an estimate a measured box of the same parent class overlaps, and keeps one of another class', () => {
    setTrackClasses(info.classes as TrackClass[]);
    const { push, at } = model();
    push(0, measured('person-a', box(0.3)), measured('person-b', box(0.31)), measured('car', box(0.3, 0.4, 2)), measured('deer', box(0.7, 0.4, 305)));
    push(100 * MS, measured('person-b', box(0.31)), measured('animal', box(0.705, 0.4, 3)));
    push(200 * MS, measured('person-b', box(0.31)), measured('animal', box(0.705, 0.4, 3)));
    const shown = at(200 * MS);
    // person-a, the car and the deer are estimates 200 ms old; person-b and the animal are measured.
    expect(shown.map(({ identity }) => identity).sort()).toEqual(['animal', 'car', 'person-b']);
    expect(shown.find(({ identity }) => identity === 'car')).toMatchObject({ status: 'estimated', parent: 2 });
  });

  it('keeps the more recent of two overlapping estimates, and the higher track ID on a tie', () => {
    const { push, at } = model();
    push(0, measured('a', box(0.3)), measured('b', box(0.31)), measured('x', box(0.7)), measured('y', box(0.71)));
    push(100 * MS, measured('b', box(0.31)));
    expect(at(300 * MS).map(({ identity }) => identity)).toEqual(['b', 'y']);
  });

  it('does not let a still box held at an old sample hide a fresher estimate of a car passing in front', () => {
    setStillTracks([['parked', T - 60 * SEC]]);
    const { push, at } = model();
    push(-3 * SEC, measured('parked', box(0.3, 0.4, 2, 0.2)));
    push(0, measured('moving', box(0.31, 0.4, 2, 0.2)));
    expect(at(0).map(({ identity }) => identity).sort()).toEqual(['moving', 'parked']);
    expect(at(50 * MS).map(({ identity }) => identity).sort()).toEqual(['moving', 'parked']);
  });

  it('keeps the estimate resting on the sample nearer the picture, before or after it', () => {
    const { push, at } = model();
    // a: between samples 900 ms apart, 450 ms from either; b: 50 ms past its only sample.
    push(0, measured('a', box(0.3)));
    push(400 * MS, measured('b', box(0.31)));
    push(900 * MS, measured('a', box(0.3)));
    expect(at(450 * MS).map(({ identity, status }) => [identity, status])).toEqual([['b', 'estimated']]);
  });

  it('does not hide boxes that overlap less than 0.30', () => {
    const { push, at } = model();
    push(0, measured('a', box(0.3)), measured('b', box(0.36)));
    push(100 * MS, measured('b', box(0.36)));
    // Two 0.1 wide boxes 0.06 apart: IoU 0.04 / 0.16 = 0.25.
    expect(at(100 * MS)).toHaveLength(2);
  });
});

describe('numbers and classes', () => {
  it('numbers each class in order of appearance, never reuses a living track’s number, and starts again once all ended', () => {
    const { push, at } = model();
    push(0, measured('p1', box(0.1)), measured('p2', box(0.3)), measured('v1', box(0.5, 0.4, 2)));
    push(100 * MS, { op: 'end', id: 'p1' }, measured('p3', box(0.7)));
    const numbers = () => Object.fromEntries(at(100 * MS).map(({ identity, number }) => [identity, number]));
    expect(numbers()).toMatchObject({ p2: 2, p3: 3, v1: 1 });
    push(200 * MS, { op: 'end', id: 'p2' }, { op: 'end', id: 'p3' });
    push(300 * MS, measured('p4', box(0.1)), { op: 'handover', id: 'v1', next: 'v2' }, measured('v2', box(0.5, 0.4, 2)));
    // At 500 ms p2 and p3 have faded out.
    expect(Object.fromEntries(at(500 * MS).map(({ identity, number }) => [identity, number]))).toEqual({ p4: 1, v1: 1 });
  });

  it('names classes and their parents from /info.classes, and a code it does not list by its class', () => {
    setTrackClasses(info.classes as TrackClass[]);
    const { push, at } = model();
    push(0, measured('deer', box(0.1, 0.4, 305)), measured('odd', box(0.4, 0.4, 999)), measured('car', box(0.7, 0.4, 2)));
    const kinds = Object.fromEntries(at(0).map(({ identity, parent, className }) => [identity, [parent, className]]));
    expect(kinds).toEqual({ deer: [3, 'deer'], odd: [0, null], car: [2, 'vehicle'] });
    setTrackClasses(undefined);
    expect(at(0).find(({ identity }) => identity === 'deer')).toMatchObject({ parent: 3, className: 'animal' });
    expect(at(0).find(({ identity }) => identity === 'odd')).toMatchObject({ parent: 0, className: null });
    expect(at(0).find(({ identity }) => identity === 'car')).toMatchObject({ parent: 2, className: 'vehicle' });
  });

  it('a person found to be riding becomes a cyclist from the newest sample, counted among the cyclists', () => {
    setTrackClasses(info.classes as TrackClass[]);
    const { push, at } = model();
    push(0, measured('p1', box(0.1)), measured('p2', box(0.3)), measured('c1', box(0.6, 0.4, 101)));
    push(100 * MS, measured('p1', box(0.1)), measured('p2', box(0.32, 0.4, 101)), measured('c1', box(0.6, 0.4, 101)));
    const seen = () => Object.fromEntries(at(100 * MS).map(({ identity, className, parent, number }) => [identity, [className, parent, number]]));
    expect(seen()).toEqual({ p1: ['person', 1, 1], p2: ['cyclist', 1, 2], c1: ['cyclist', 1, 1] });
    // A late sample from before the change changes nothing.
    push(50 * MS, measured('p2', box(0.31)));
    expect(seen()).toMatchObject({ p2: ['cyclist', 1, 2] });
    setTrackClasses(undefined);
  });
});

describe('objects that are not moving', () => {
  it('holds a still track at its last measured box between samples 5 s apart, until operation 3', () => {
    setStillTracks([['car', T - 60 * SEC]]);
    const { push, one } = model();
    push(0, measured('car', box(0.3)));
    // Live: the next sample has not come yet.
    for (const t of [0, SEC, 2.5 * SEC, 4.9 * SEC]) {
      expect(one(t), `at ${t}`).toMatchObject({ status: 'measured', dashed: false, still: true, opacity: 1, x: 0.3 });
    }
    push(5 * SEC, measured('car', box(0.302)));
    expect(one(2.5 * SEC)!.x).toBeCloseTo(0.301);
    expect(one(9 * SEC)).toMatchObject({ still: true, status: 'measured' });
    push(9.5 * SEC, { op: 'end', id: 'car' });
    expect(one(9.4 * SEC)).toMatchObject({ still: true, opacity: 1 });
    expect(one(9.6 * SEC)!.opacity).toBeCloseTo(0.5);
    expect(one(9.7 * SEC)).toBeUndefined();
  });

  it('keeps a still track still when its mirror entry leaves just before its operation 3, and not once it moves', () => {
    setStillTracks([['car', T - 60 * SEC], ['bike', T - 60 * SEC]]);
    const { push, one, at } = model();
    push(0, measured('car', box(0.3)), measured('bike', box(0.7, 0.1)));
    expect(at(SEC).map(({ still }) => still)).toEqual([true, true]);
    // Both entries leave the mirror: the car ended (its operation 3 is still on its way), the bike set off.
    setStillTracks([]);
    push(2 * SEC, measured('car', box(0.301)), measured('bike', box(0.75, 0.1)));
    const bike = () => at(2.2 * SEC).find(({ identity }) => identity === 'bike');
    expect(at(2.2 * SEC).find(({ identity }) => identity === 'car')).toMatchObject({ still: true, status: 'measured' });
    expect(bike()).toMatchObject({ still: false, status: 'estimated' });
    expect(at(3 * SEC).map(({ identity }) => identity)).toEqual(['car']);
    push(3.5 * SEC, { op: 'end', id: 'car' });
    expect(one(3.6 * SEC)).toMatchObject({ identity: 'car', still: true });
    expect(one(3.6 * SEC)!.opacity).toBeCloseTo(0.5);
    expect(one(3.7 * SEC)).toBeUndefined();
  });

  it('knows a still track from the attribute at its first sample, as when a view opens onto a parked car', () => {
    setStillTracks([['car', T - 3_600 * SEC]]);
    const { push, one } = model();
    // The seed: the parked car's last two samples, the older 1.7 s before the first picture.
    push(-1_700 * MS, measured('car', box(0.3)));
    push(-700 * MS, measured('car', box(0.3)));
    for (let t = 0; t <= 3 * SEC; t += 100 * MS) expect(one(t), `at ${t}`).toMatchObject({ still: true, opacity: 1 });
  });

  it('follows the page’s set as it changes, and only from stationary_since_us on', () => {
    const { push, one } = model();
    push(0, measured('car', box(0.3)));
    expect(one(SEC)).toBeUndefined();
    setStillTracks([['car', T + 2 * SEC]]);
    expect(one(SEC)).toBeUndefined();
    expect(one(3 * SEC)).toMatchObject({ still: true });
    // Left out of the set (as when its entry leaves the mirror at its end), it stays still while it stays put.
    setStillTracks([]);
    expect(one(3 * SEC)).toMatchObject({ still: true });
  });

  it('stops holding a track at once when its entry stays in the mirror and the server says it is moving', () => {
    setStillTracks([['car', T - 60 * SEC]]);
    const { push, one } = model();
    push(0, measured('car', box(0.315)));
    expect(one(500 * MS)).toMatchObject({ still: true });
    // Moved 1 % from where the view first saw it, 2.5 % from the server's anchor: the server clears stationary_since_us.
    setStillTracks([['car', null]]);
    push(SEC, measured('car', box(0.325)));
    expect(one(SEC + 200 * MS)).toMatchObject({ still: false, status: 'estimated' });
    expect(one(5 * SEC)).toBeUndefined();
  });

  it('holds a track whose entry left the mirror only within 2 % of its box at stationary_since_us', () => {
    const { push, one } = model();
    // Parked at 0.30 from 0 s, then creeping to 0.315 by 10 s, still inside the server's 2 % radius.
    for (let t = 0; t <= 10 * SEC; t += SEC) push(t, measured('car', box(0.3 + t / SEC * 0.0015)));
    setStillTracks([['car', T]]);
    expect(one(10 * SEC)).toMatchObject({ still: true });
    // Its entry leaves; the next box is 1 % from the last one but 2.5 % from where it parked.
    setStillTracks([]);
    push(11 * SEC, measured('car', box(0.325)));
    expect(one(11.2 * SEC)).toMatchObject({ still: false, status: 'estimated' });
  });

  it('falls back to 30 s of samples within 2 % of the picture width when the page knows nothing', () => {
    const { push, one } = model();
    for (let t = 0; t <= 30 * SEC; t += SEC) push(t, measured('car', box(0.3 + (t / SEC % 2) * 0.005)));
    for (let t = 0; t <= 28 * SEC; t += SEC) push(t, measured('walker', box(0.05 + t / SEC * 0.03, 0.1)));
    // Not 30 s yet at 29.5 s: the car is an estimate between samples 1 s apart; the walker has gone.
    expect(one(29.5 * SEC)).toMatchObject({ identity: 'car', still: false, status: 'estimated', dashed: true });
    // From the 30 s sample on it is not moving: held at its last box, the walker long gone.
    expect(one(32 * SEC)).toMatchObject({ identity: 'car', still: true, status: 'measured', dashed: false });
  });

  it('does not take a track that moved more than 2 % of the width as still', () => {
    const { push, at } = model();
    for (let t = 0; t <= 40 * SEC; t += SEC) push(t, measured('drifter', box(0.3 + (t / SEC) * 0.001)));
    expect(at(40 * SEC)[0]).toMatchObject({ still: false });
    expect(at(41 * SEC)).toEqual([]);
  });
});

describe('a recorded lane that asked for operation 6, still (parked replay)', () => {
  const still = (id: string): TrackOp => ({ op: 'still', id });
  function recorded() {
    const overlays = new Overlays({ stillOps: true });
    const push = (at: number, ...entries: TrackOp[]) => overlays.push({ kind: 'tracks', sampleUs: T + at, entries });
    const one = (pts: number, playing = true) => {
      const boxes = overlays.at(T + pts, 9 / 16, playing);
      expect(boxes.length).toBeLessThanOrEqual(1);
      return boxes[0] as DrawnBox | undefined;
    };
    return { overlays, push, one, at: (pts: number) => overlays.at(T + pts) };
  }

  it('draws a track faint from the seed’s operation 6 on the first picture, and holds it until the next sample', () => {
    const { push, one } = recorded();
    // The seed after a seek: the parked car's last stored sample, 4.5 s before the picture landed on.
    push(-4_500 * MS, measured('car', box(0.3)), still('car'));
    expect(one(0, false)).toMatchObject({ still: true, status: 'measured', dashed: false, opacity: 1, x: 0.3 });
    for (const t of [100 * MS, 2 * SEC, 4.9 * SEC, 30 * SEC]) expect(one(t), `at ${t}`).toMatchObject({ still: true, x: 0.3 });
  });

  it('holds a still track between stored samples 5 s apart, and lets it go at the first sample without operation 6', () => {
    const { push, one } = recorded();
    push(0, measured('car', box(0.3)), still('car'));
    push(5 * SEC, measured('car', box(0.301)), still('car'));
    expect(one(2.5 * SEC)).toMatchObject({ still: true, status: 'measured' });
    // It drives off: the next samples come without operation 6.
    push(5_100 * MS, measured('car', box(0.33)));
    push(5_200 * MS, measured('car', box(0.36)));
    expect(one(5 * SEC)).toMatchObject({ still: true });
    expect(one(5_100 * MS)).toMatchObject({ still: false, status: 'measured' });
    expect(one(5_300 * MS)).toMatchObject({ still: false, status: 'estimated' });
    // Past the estimate it is gone, where a still box would have stayed.
    expect(one(6 * SEC)).toBeUndefined();
  });

  it('holds a faint box at its measured rectangle until the next sample’s time, with or without that sample', () => {
    // A still sample is not drawn moving toward the next one, as live holds a parked car.
    const rect = (b: DrawnBox | undefined) => b && [b.x, b.y, b.width, b.height].map((v) => Math.round(v * 1e6) / 1e6);
    const { push, one } = recorded();
    push(0, measured('car', box(0.3, 0.4, 1, 0.1, 0.2)), still('car'));
    // Only the first sample has arrived.
    expect(rect(one(2.5 * SEC))).toEqual([0.3, 0.4, 0.1, 0.2]);
    // The next one, still too, a little to the side and larger: buffered, it moves nothing before its time.
    push(5 * SEC, measured('car', box(0.31, 0.41, 1, 0.12, 0.22)), still('car'));
    for (const t of [100 * MS, 2.5 * SEC, 4_999 * MS]) expect(rect(one(t)), `at ${t}`).toEqual([0.3, 0.4, 0.1, 0.2]);
    expect(rect(one(5 * SEC))).toEqual([0.31, 0.41, 0.12, 0.22]);
    // A moving sample after a still one: the box jumps to it at its time, not before.
    push(6 * SEC, measured('car', box(0.5, 0.41, 1, 0.12, 0.22)));
    for (const t of [5_100 * MS, 5_900 * MS]) {
      expect(one(t), `at ${t}`).toMatchObject({ still: true });
      expect(rect(one(t)), `at ${t}`).toEqual([0.31, 0.41, 0.12, 0.22]);
    }
    expect(one(6 * SEC)).toMatchObject({ still: false, x: 0.5 });
  });

  it('is still again from the next sample with operation 6, and fades where measured at its end', () => {
    const { push, one } = recorded();
    push(0, measured('car', box(0.3)));
    push(100 * MS, measured('car', box(0.3)), still('car'));
    expect(one(50 * MS)).toMatchObject({ still: false });
    expect(one(3 * SEC)).toMatchObject({ still: true });
    push(3_500 * MS, { op: 'end', id: 'car' });
    expect(one(3_400 * MS)).toMatchObject({ still: true, opacity: 1 });
    expect(one(3_600 * MS)!.opacity).toBeCloseTo(0.5);
    expect(one(3_700 * MS)).toBeUndefined();
  });

  it('never takes the mirror’s word, nor 30 s in one place, for a recorded track', () => {
    // The mirror says the car is moving now (it drove off since), and the bike parked now: neither counts.
    setStillTracks([['car', null], ['bike', T - 3_600 * SEC]]);
    const { push, at } = recorded();
    for (let t = 0; t <= 40 * SEC; t += SEC) {
      push(t, measured('car', box(0.3)), ...(t > 0 ? [still('car')] : []), measured('bike', box(0.7, 0.1)));
    }
    const shown = (pts: number) => Object.fromEntries(at(pts).map(({ identity, still }) => [identity, still]));
    expect(shown(0)).toEqual({ car: false, bike: false });
    expect(shown(35 * SEC)).toEqual({ car: true, bike: false });
    // The same samples on a lane without operation 6 (no analysis.still): today's rules, the mirror's word first.
    const plain = model();
    for (let t = 0; t <= 40 * SEC; t += SEC) plain.push(t, measured('car', box(0.3)), measured('bike', box(0.7, 0.1)));
    expect(Object.fromEntries(plain.at(35 * SEC).map(({ identity, still }) => [identity, still]))).toEqual({ car: false, bike: true });
  });

  it('keeps a still track past 40 s with no sample, as a parked car resting on its last box', () => {
    const { push, one } = recorded();
    push(0, measured('car', box(0.3)), still('car'));
    expect(one(60 * SEC)).toMatchObject({ still: true, x: 0.3 });
    expect(one(120 * SEC)).toMatchObject({ still: true, x: 0.3 });
  });

  it('draws a moving track as today, never faint', () => {
    const { push, one } = recorded();
    walk(push, 'walker', 0, 2 * SEC);
    for (let t = 0; t <= 2 * SEC; t += 100 * MS) expect(one(t), `at ${t}`).toMatchObject({ still: false });
  });
});

describe('the history kept: 40 s behind the picture asked for', () => {
  it('keeps a track’s first time and its fade-in when its old samples are trimmed', () => {
    const { push, at, one } = model();
    for (let t = 0; t <= 45 * SEC; t += SEC) {
      push(t, measured('walker', box(0.1 + t / SEC * 0.01)));
      at(t);
    }
    expect(one(45 * SEC)).toMatchObject({ firstUs: T, opacity: 1 });
    // The samples before 5 s are gone; the one at 5 s is still drawn, at full opacity.
    expect(one(5 * SEC)).toMatchObject({ firstUs: T, opacity: 1, status: 'measured' });
  });

  it('keeps a track that has not ended while it is not moving, by the page’s word or by its samples', () => {
    setStillTracks([['car', T - 60 * SEC]]);
    const { overlays, push, at, one } = model();
    push(0, measured('car', box(0.3)));
    for (let t = 0; t <= 30 * SEC; t += SEC) push(t, measured('parked', box(0.7, 0.1)));
    at(0);
    for (let t = SEC; t <= 80 * SEC; t += SEC) at(t);
    expect(overlays.size).toBe(2);
    expect(at(80 * SEC).map(({ identity, still }) => [identity, still])).toEqual([['car', true], ['parked', true]]);
    push(81 * SEC, { op: 'end', id: 'car' }, { op: 'end', id: 'parked' });
    expect(at(81 * SEC)).toHaveLength(2);
    expect(one(81.2 * SEC)).toBeUndefined();
  });

  it('stays bounded while records come in and no picture is asked for', () => {
    const { overlays, push, at } = model();
    for (let t = 0; t <= 120 * SEC; t += SEC) push(t, measured(`walker-${t / SEC}`, box(0.5)));
    expect(overlays.size).toBeLessThanOrEqual(46);
    expect(at(120 * SEC)).toHaveLength(1);
  });

  it('keeps trimming after a picture far ahead when pictures come back to now', () => {
    const { overlays, push, at } = model();
    push(3_600 * SEC, measured('ahead', box(0.5)));
    at(3_600 * SEC);
    for (let t = 0; t <= 120 * SEC; t += SEC) {
      push(t, measured(`walker-${t / SEC}`, box(0.5)));
      at(t);
    }
    expect(overlays.size).toBeLessThanOrEqual(43);
    expect(at(120 * SEC).map(({ identity }) => identity)).toEqual(['walker-120']);
  });

  it('lets go of a moving track that has not ended after 40 s without a sample', () => {
    const { overlays, push, at } = model();
    walk(push, 'walker', 0, SEC);
    at(0);
    at(40 * SEC);
    expect(overlays.size).toBe(1);
    at(41 * SEC + 1);
    expect(overlays.size).toBe(0);
  });
});

it('uses observed intervals and has a nonregressing handoff floor even without paired stamps', () => {
  const period = estimatePeriod(estimatePeriod(0, 50_000), 70_000);
  expect(period).toBe(55_000);
  expect(handoffFloor(1_000_000, 50_000, period, true)).toBe(977_500);
  expect(handoffFloor(1_000_000, 50_000, period, false)).toBe(950_000);
});

describe('the newest sample of moving tracks, for how late a live view’s boxes are', () => {
  it('leaves out a track not moving by the painter’s own decision: the mirror’s word first, then the samples', () => {
    const { overlays, push } = model();
    walk(push, 'walker', 0, 1 * SEC);
    // A car the mirror says is parked, measured again later; the server's refresh of it says nothing about lag.
    push(0, measured('car', box(0.7)));
    push(3 * SEC, measured('car', box(0.7)));
    setStillTracks([['car', T - 60 * SEC], ['walker', null]]);
    // Asked before anything is painted: the same answer as after.
    expect(overlays.newestMovingUs()).toBe(T + 1 * SEC);
    overlays.at(T + 3 * SEC);
    expect(overlays.newestMovingUs()).toBe(T + 1 * SEC);
    // The server says the car moves again: its samples count.
    setStillTracks([['car', null], ['walker', null]]);
    expect(overlays.newestMovingUs()).toBe(T + 3 * SEC);
    // With no word from the mirror, 30 s in one place by its samples makes it still.
    setStillTracks([]);
    for (let t = 4 * SEC; t <= 34 * SEC; t += 5 * SEC) push(t, measured('car', box(0.7)));
    expect(overlays.newestMovingUs()).toBe(T + 1 * SEC);
    // Only samples after `since` count.
    expect(overlays.newestMovingUs(T + 2 * SEC)).toBeNull();
  });
});
