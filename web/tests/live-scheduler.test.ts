import { expect, it, vi } from 'vitest';
import { DecodedBudget, frameBytes, holdRoomUs, LiveDecodedPool, LiveReadyQueue, readyLimit } from '../src/lib/sw/live-scheduler';
import { chooseStream, DecoderPressure } from '../src/lib/sw/stream-choice';

function frame() {
  return { codedWidth: 2, codedHeight: 2, close: vi.fn(), allocationSize: () => 16 } as unknown as VideoFrame;
}

it('preserves the first picture then drops every superseded due frame', () => {
  const dropped = vi.fn();
  const queue = new LiveReadyQueue(dropped);
  for (const ptsUs of [10, 20, 30, 40]) queue.push(frame(), { ptsUs, still: false }, true, 4);
  expect(queue.take(35, 0, 0, true)?.info.ptsUs).toBe(10);
  expect(queue.take(35, 0, 0, false)?.info.ptsUs).toBe(30);
  expect(dropped).toHaveBeenCalledOnce();
  expect(queue.take(35, 0, 0, false)).toBeNull();
  queue.clear();
});

it('shares the decoded byte budget and releases dropped or selected frames', () => {
  const budget = new DecodedBudget(32);
  const dropped = vi.fn();
  const left = new LiveReadyQueue(dropped, budget);
  const right = new LiveReadyQueue(dropped, budget);
  left.push(frame(), { ptsUs: 10, still: false }, true, 4);
  right.push(frame(), { ptsUs: 10, still: false }, true, 4);
  right.push(frame(), { ptsUs: 20, still: false }, true, 4);
  expect(right.length).toBe(1);
  expect(dropped).toHaveBeenCalledOnce();
  const survivor = right.take(20, 0, 0, true);
  expect(survivor?.info.ptsUs).toBe(20);
  survivor?.frame.close();
  left.take(10, 0, 0, true)?.frame.close();
  right.push(frame(), { ptsUs: 20, still: false }, true, 4);
  expect(right.length).toBe(1);
  right.clear();
  expect(budget.retained).toBe(0);
});

it('keeps a picture taken with hold counted in the budget until its release, given back once', () => {
  const budget = new DecodedBudget(48);
  const queue = new LiveReadyQueue(vi.fn(), budget);
  for (const ptsUs of [10, 20]) queue.push(frame(), { ptsUs, still: false }, true, 6);
  const kept = queue.take(15, 0, 0, true, -Infinity, true, -Infinity, true)!;
  expect(kept.info.ptsUs).toBe(10);
  expect(queue.retainedBytes).toBe(16);
  expect(budget.retained).toBe(32);
  // The kept picture still takes its place: two more fit only by dropping the oldest queued one.
  queue.push(frame(), { ptsUs: 30, still: false }, false, 6);
  queue.push(frame(), { ptsUs: 40, still: false }, false, 6);
  expect(queue.length).toBe(2);
  expect(budget.retained).toBe(48);
  kept.release!();
  kept.release!();
  expect(budget.retained).toBe(32);
  // Taken without hold, a picture gives its place back as it leaves the queue.
  const shown = queue.take(45, 0, 0, true)!;
  expect(shown.release).toBeUndefined();
  expect(budget.retained).toBe(16);
  queue.clear();
  expect(budget.retained).toBe(0);
});

it('evicts even the retained first frame when the shared pool is full', () => {
  const shared = new DecodedBudget(48);
  const left = new LiveReadyQueue(vi.fn(), shared);
  const right = new LiveReadyQueue(vi.fn(), shared);
  left.push(frame(), { ptsUs: 5, still: false }, false, 6);
  for (const ptsUs of [10, 20, 30]) right.push(frame(), { ptsUs, still: false }, true, 6);
  expect(right.take(30, 0, 0, true)?.info.ptsUs).toBe(20);
  expect(right.take(30, 0, 0, true)?.info.ptsUs).toBe(30);
});

it('keeps enough ready pictures for the hold', () => {
  expect(readyLimit(100_000, 40_000)).toBe(7);
});

it('picks by both device dimensions and reports overrides and codec failure', () => {
  const base = { display: { width: 704, height: 480 }, sub: { width: 704, height: 480 },
    mainAvailable: true, subAvailable: true, pressure: false };
  expect(chooseStream(base)).toEqual({ profile: 'sub', reason: 'size' });
  const large = { ...base, display: { width: 704, height: 481 } };
  expect(chooseStream(large)).toEqual({ profile: 'main', reason: 'size' });
  expect(chooseStream({ ...large, mainAvailable: false })).toEqual({ profile: 'sub', reason: 'codec' });
  expect(chooseStream({ ...large, requested: 'sub' })).toEqual({ profile: 'sub', reason: 'application' });
  expect(chooseStream({ ...large, pressure: true })).toEqual({ profile: 'sub', reason: 'decoder-pressure' });
});

it('requires sustained overload, a quiet recovery window and a longer cooldown on relapse', () => {
  const pressure = new DecoderPressure();
  let frames = 0;
  let misses = 0;
  let now = 0;
  pressure.observe(now, frames, misses);
  const advance = (seconds: number, miss: number) => {
    for (let i = 0; i < seconds; i++) pressure.observe(now += 1_000, frames += 100, misses += miss);
  };
  advance(3, 10);
  expect(pressure.limited).toBe(false);
  advance(1, 0);
  advance(4, 10);
  expect(pressure.limited).toBe(true);
  advance(14, 0);
  expect(pressure.limited).toBe(true);
  advance(1, 0);
  expect(pressure.limited).toBe(false);
  advance(4, 10);
  advance(15, 0);
  expect(pressure.limited).toBe(true);
  advance(15, 0);
  expect(pressure.limited).toBe(false);
});

it('keeps an older due picture until its timestamp exceeds the draw budget', () => {
  const dropped = vi.fn();
  const queue = new LiveReadyQueue(dropped);
  const hold = 30_000;
  const remaining = 65_000 - hold;
  for (const ptsUs of [1_000, 20_000, 40_000]) queue.push(frame(), { ptsUs, still: false }, false, 4);
  expect(queue.take(66_000, hold, 0, false, remaining)?.info.ptsUs).toBe(1_000);
  expect(dropped).not.toHaveBeenCalled();
  expect(queue.take(86_000, hold, 0, false, remaining)?.info.ptsUs).toBe(40_000);
  expect(dropped).toHaveBeenCalledOnce();
});
it('retains a five-picture burst whose scheduled times are still within tolerance', () => {
  const dropped = vi.fn();
  const queue = new LiveReadyQueue(dropped);
  const times = [0, 50_000, 100_000, 150_000, 200_000];
  for (const ptsUs of times) queue.push(frame(), { ptsUs, still: false }, false, readyLimit(100_000, 50_000));
  for (const ptsUs of times) expect(queue.take(ptsUs + 100_000, 100_000, -1, false, 20_000)?.info.ptsUs).toBe(ptsUs);
  for (const ptsUs of [310_000, 315_000]) queue.push(frame(), { ptsUs, still: false }, false, 6);
  expect(queue.take(420_000, 100_000, -1, false, 20_000)?.info.ptsUs).toBe(310_000);
  expect(queue.take(430_000, 100_000, -1, false, 20_000)?.info.ptsUs).toBe(315_000);
  expect(dropped).not.toHaveBeenCalled();
});

it('charges full coded allocations and uses the negotiated bit depth for opaque frames', () => {
  const allocationSize = vi.fn(() => 20);
  const sized = { codedWidth: 8, codedHeight: 4, allocationSize } as unknown as VideoFrame;
  expect(frameBytes(sized)).toBe(20);
  expect(allocationSize).toHaveBeenCalledWith({ rect: { x: 0, y: 0, width: 8, height: 4 } });
  allocationSize.mockImplementation(() => { throw new Error('Opaque'); });
  expect(frameBytes(sized)).toBe(48);
  expect(frameBytes(sized, 10)).toBe(96);
  // Hardware output without a format always throws when asked: it is not asked.
  allocationSize.mockClear();
  expect(frameBytes({ ...sized, format: null } as unknown as VideoFrame, 10)).toBe(96);
  expect(allocationSize).not.toHaveBeenCalled();
});

it('fits ten 4K 20 fps views at 100 ms and isolates a lane with a one-second hold', () => {
  const shared = new DecodedBudget();
  const frame4k = () => ({ codedWidth: 3840, codedHeight: 2160, format: 'NV12', close: vi.fn() }) as unknown as VideoFrame;
  const dropped = vi.fn();
  const lanes = Array.from({ length: 10 }, () => new LiveReadyQueue<{ ptsUs: number; still: boolean }>(dropped, shared));
  for (const lane of lanes) {
    for (const ptsUs of [0, 50_000, 100_000]) lane.push(frame4k(), { ptsUs, still: false }, false, readyLimit(100_000, 50_000));
  }
  expect(dropped).not.toHaveBeenCalled();
  const longHold = new LiveReadyQueue(vi.fn(), shared);
  for (let i = 0; i < 20; i++) longHold.push(frame4k(), { ptsUs: i * 50_000, still: false }, false, readyLimit(1_000_000, 50_000));
  expect(longHold.length).toBe(10);
  lanes[0].push(frame4k(), { ptsUs: 150_000, still: false }, false, 6);
  expect(dropped).not.toHaveBeenCalled();
});

it('holds five opaque 10-bit 4K frames in one lane', () => {
  const dropped = vi.fn();
  const lane = new LiveReadyQueue(dropped, new DecodedBudget());
  for (let i = 0; i < 5; i++) {
    lane.push({ codedWidth: 3840, codedHeight: 2160, close: vi.fn() } as unknown as VideoFrame,
      { ptsUs: i * 50_000, still: false }, false, 5, 10);
  }
  expect(lane.length).toBe(5);
  expect(dropped).not.toHaveBeenCalled();
  lane.clear(false);
});

function displayedLanes(depth: number, count = 12, pool = new LiveDecodedPool()) {
  const bytes = depth === 8 ? 12_441_600 : 24_883_200;
  const lanes = Array.from({ length: count }, () => {
    const seat = pool.lane();
    seat.pictureSize(bytes);
    seat.show(true);
    const dropped = vi.fn();
    const queue = new LiveReadyQueue(dropped, undefined, seat);
    return { seat, queue, dropped, push: (ptsUs: number) => queue.push(frame(), { ptsUs, still: false }, false, 25, depth, bytes) };
  });
  return { pool, bytes, lanes };
}

it.each([8, 10])('keeps two pictures in all twelve %i-bit 4K lanes', (depth) => {
  const { pool, bytes, lanes } = displayedLanes(depth);
  for (const { push } of lanes) for (const at of [0, 50_000]) push(at);
  expect(pool.capacity).toBe(Math.max(512 * 1024 * 1024, bytes * 24));
  for (const { queue, dropped } of lanes) {
    expect(queue.length).toBe(2);
    expect(dropped).not.toHaveBeenCalled();
  }
});

it('lets eight promptly painted lanes draw while four lanes hold long', () => {
  const { lanes } = displayedLanes(8);
  for (const { push } of lanes.slice(0, 4)) for (let i = 0; i < 20; i++) push(i * 50_000);
  const timely = lanes.slice(4);
  for (const at of [0, 50_000, 100_000]) for (const { push } of timely) expect(push(at)).toBe(true);
  for (const { queue, dropped } of timely) {
    expect(queue.length).toBe(3);
    for (const at of [0, 50_000, 100_000]) {
      const next = queue.take(at, 0, 0, false);
      expect(next?.info.ptsUs).toBe(at);
      next?.frame.close();
    }
    expect(dropped).not.toHaveBeenCalled();
  }
  expect(lanes.slice(0, 4).map(({ queue }) => queue.length)).toEqual([3, 3, 3, 3]);
});

it('changes the queued cap from twelve displayed lanes to one and back', () => {
  const { lanes } = displayedLanes(8);
  const [solo, ...others] = lanes;
  for (let i = 0; i < 12; i++) solo.push(i);
  expect(solo.queue.length).toBe(3);
  for (const { seat } of others) seat.show(false);
  for (let i = 12; i < 22; i++) solo.push(i);
  expect(solo.queue.length).toBe(10);
  for (const { seat } of others) seat.show(true);
  expect(solo.queue.length).toBe(3);
  expect(solo.queue.oldest).toBe(19);
});

it.each([9, 12])('reclaims space from a 128 MiB archive before %i live 10-bit lanes need their floors', (count) => {
  const pool = new LiveDecodedPool();
  const archivePicture = 64 * 1024 * 1024;
  const archive = pool.archiveView(() => archive.budget.release(archivePicture));
  expect(archive.budget.reserve(archivePicture)).toBe(true);
  expect(archive.budget.reserve(archivePicture)).toBe(true);
  const { bytes, lanes } = displayedLanes(10, count, pool);
  expect(archive.budget.retained).toBe(count === 9 ? archivePicture : 0);
  expect(pool.capacity).toBe(Math.max(512 * 1024 * 1024, 2 * count * bytes));
  for (const { push, queue, dropped } of lanes) {
    expect(push(0)).toBe(true);
    expect(push(50_000)).toBe(true);
    expect(queue.retainedBytes).toBe(2 * bytes);
    expect(dropped).not.toHaveBeenCalled();
  }
});

it('keeps two pictures in a live lane with a floor above 128 MiB and frees them on hide', () => {
  const pool = new LiveDecodedPool();
  const bytes = 68 * 1024 * 1024;
  const seat = pool.lane();
  seat.pictureSize(bytes);
  seat.show(true);
  const queue = new LiveReadyQueue(vi.fn(), undefined, seat);
  for (const ptsUs of [0, 50_000]) expect(queue.push(frame(), { ptsUs, still: false }, false, 4, 10, bytes)).toBe(true);
  expect(queue.retainedBytes).toBe(2 * bytes);
  expect(pool.limit(seat)).toBe(2 * bytes);
  seat.show(false);
  expect(queue.retainedBytes).toBe(0);
  expect(seat.retained).toBe(0);
});


it('counts a hidden lane’s kept picture when it reclaims archive pictures for a lane that comes into view', () => {
  const pool = new LiveDecodedPool();
  const picture = 64 * 1024 * 1024;
  // A live view keeps the picture on screen (taken with hold), then is hidden with it still kept.
  const hidden = pool.lane();
  hidden.pictureSize(picture);
  hidden.show(true);
  const hiddenQueue = new LiveReadyQueue(vi.fn(), undefined, hidden);
  expect(hiddenQueue.push(frame(), { ptsUs: 0, still: false }, true, 4, 8, picture)).toBe(true);
  const kept = hiddenQueue.take(0, 0, 0, true, -Infinity, true, -Infinity, true)!;
  hidden.show(false);
  expect(hidden.retained).toBe(picture);
  // 384 MiB of recorded pictures across three archive views, each giving one back when asked.
  const archives = [0, 1, 2].map(() => {
    const view = pool.archiveView(() => view.budget.release(picture));
    expect(view.budget.reserve(picture)).toBe(true);
    expect(view.budget.reserve(picture)).toBe(true);
    return view;
  });
  // A lane comes into view: both of its two promised pictures fit.
  const seat = pool.lane();
  seat.pictureSize(picture);
  seat.show(true);
  const queue = new LiveReadyQueue(vi.fn(), undefined, seat);
  expect(queue.push(frame(), { ptsUs: 0, still: false }, false, 4, 8, picture)).toBe(true);
  expect(queue.push(frame(), { ptsUs: 50_000, still: false }, false, 4, 8, picture)).toBe(true);
  expect(archives.reduce((sum, { budget }) => sum + budget.retained, 0)).toBe(5 * picture);
  // Let go, the kept picture's place goes back.
  kept.release!();
  expect(hidden.retained).toBe(0);
  queue.clear();
});

it('takes a hidden lane’s kept picture back first when a shown lane cannot admit a picture inside its reservation', () => {
  const pool = new LiveDecodedPool();
  const picture = 64 * 1024 * 1024;
  const hidden = pool.lane();
  hidden.pictureSize(picture);
  hidden.show(true);
  const hiddenQueue = new LiveReadyQueue(vi.fn(), undefined, hidden);
  expect(hiddenQueue.push(frame(), { ptsUs: 0, still: false }, true, 4, 8, picture)).toBe(true);
  const kept = hiddenQueue.take(0, 0, 0, true, -Infinity, true, -Infinity, true)!;
  const letGo = vi.fn(() => kept.release!());
  hidden.keeping(letGo);
  hidden.show(false);
  // Four shown lanes, 128 MiB reserved each (the whole pool), no archive pictures: each admits its first picture.
  const lanes = [0, 1, 2, 3].map(() => {
    const seat = pool.lane();
    seat.pictureSize(picture);
    seat.show(true);
    return new LiveReadyQueue(vi.fn(), undefined, seat);
  });
  for (const queue of lanes) expect(queue.push(frame(), { ptsUs: 0, still: false }, true, 4, 8, picture)).toBe(true);
  expect(letGo).toHaveBeenCalledOnce();
  expect(hidden.retained).toBe(0);
  for (const queue of lanes) queue.clear();
});

it('takes a hidden lane’s kept picture back before any recorded picture when a shown lane’s reservation grows', () => {
  const pool = new LiveDecodedPool();
  const picture = 64 * 1024 * 1024;
  const hidden = pool.lane();
  hidden.pictureSize(picture);
  hidden.show(true);
  const hiddenQueue = new LiveReadyQueue(vi.fn(), undefined, hidden);
  expect(hiddenQueue.push(frame(), { ptsUs: 0, still: false }, true, 4, 8, picture)).toBe(true);
  const kept = hiddenQueue.take(0, 0, 0, true, -Infinity, true, -Infinity, true)!;
  const letGo = vi.fn(() => kept.release!());
  hidden.keeping(letGo);
  hidden.show(false);
  // Three shown lanes reserving 128 MiB each, the hidden 64 MiB picture and 64 MiB of recorded pictures: the whole pool.
  for (let i = 0; i < 3; i++) {
    const seat = pool.lane();
    seat.pictureSize(picture);
    seat.show(true);
  }
  const reclaim = vi.fn((limit: number) => { if (archive.budget.retained > limit) archive.budget.release(picture); });
  const archive = pool.archiveView(reclaim);
  expect(archive.budget.reserve(picture)).toBe(true);
  // A fourth shown lane measures its first pictures (32 MiB): its new 64 MiB reservation puts the pool over.
  const seat = pool.lane();
  seat.show(true);
  seat.pictureSize(picture / 2);
  expect(letGo).toHaveBeenCalledOnce();
  expect(hidden.retained).toBe(0);
  expect(reclaim).not.toHaveBeenCalled();
  expect(archive.budget.retained).toBe(picture);
  archive.close();
});

it('removes a hidden lane when an eviction reports no progress', () => {
  const pool = new LiveDecodedPool();
  const seat = pool.lane();
  seat.show(true);
  const queue = { oldest: 0, evict: vi.fn(() => {
    if (queue.evict.mock.calls.length > 1) throw new Error('A hidden lane eviction must make progress.');
  }) };
  seat.queues.add(queue);
  seat.show(false);
  expect(queue.evict).toHaveBeenCalledOnce();
  expect(seat.fits(1)).toBe(false);
});

it('works out the hold a view’s decoded memory carries at its picture size and rate', () => {
  const picture = 3840 * 2160 * 1.5;
  const period = 1_000_000 / 30;
  // 128 MiB holds ten 4K pictures: two of margin, and the one due, leave seven frame intervals.
  expect(holdRoomUs(128 * 1024 * 1024, picture, period)).toBeCloseTo(7 * period);
  // One kept on screen takes one more.
  expect(holdRoomUs(128 * 1024 * 1024, picture, period, true)).toBeCloseTo(6 * period);
  // Too little for any hold, and no limit before the size is known.
  expect(holdRoomUs(2 * picture, picture, period)).toBe(0);
  expect(holdRoomUs(128 * 1024 * 1024, 0, period)).toBe(Infinity);
});

it('with no picture measured in the seconds that stepped it down, it gives no share at all', () => {
  const pressure = new DecoderPressure();
  let now = 0;
  pressure.observe(now, 10, 0);
  for (let i = 0; i < 5; i++) pressure.observe(now += 1_000, 10, 0);
  expect(pressure.limited).toBe(true);
  expect(pressure.lateShare).toBeNull();
});

it('says the share of pictures late or dropped over the seconds that stepped it down, and Try again clears it', () => {
  const pressure = new DecoderPressure();
  let frames = 0, misses = 0, now = 0;
  pressure.observe(now, frames, misses);
  const advance = (seconds: number, miss: number) => {
    for (let i = 0; i < seconds; i++) pressure.observe(now += 1_000, frames += 100, misses += miss);
  };
  advance(2, 0);
  advance(4, 14);
  expect(pressure.limited).toBe(true);
  expect(pressure.lateShare).toBeCloseTo(0.14, 5);
  pressure.retry(now);
  expect(pressure.limited).toBe(false);
  // Behind again soon after: down again after 4 s, and the share is of this window only.
  advance(4, 30);
  expect(pressure.limited).toBe(true);
  expect(pressure.lateShare).toBeCloseTo(0.30, 5);
});
