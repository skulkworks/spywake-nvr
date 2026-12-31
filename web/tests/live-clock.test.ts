import { afterEach, expect, it, vi } from 'vitest';
import { ClockEstimate, LiveClock } from '../src/lib/sw/clock';
import type { MediaCommand } from '../src/lib/sw/api';

type Probe = Extract<MediaCommand, { type: 'clock' }>;

afterEach(() => vi.useRealTimers());

it('holds the old offset on the first 60 ms jump and ignores a slow round trip', () => {
  const clock = new ClockEstimate();
  clock.add({ offsetUs: 1000, rttUs: 100 }, 0);
  expect(clock.add({ offsetUs: 61_000, rttUs: 200 }, 1_000)).toBe(false);
  expect(clock.read(5_000_000)?.offsetUs).toBe(1000);
  expect(clock.add({ offsetUs: 400_000, rttUs: 250_000 }, 8_000_000)).toBe(false);
  expect(clock.read(10_000_000)?.rttUs).toBe(100);
  expect(clock.add({ offsetUs: 62_000, rttUs: 200 }, 10_500_000)).toBe(true);
  expect(clock.read(10_500_000)?.offsetUs).toBe(62_000);
});

function fixture() {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance', 'Date'] });
  const now = () => Math.round(performance.now() * 1_000);
  const sent: Probe[] = [];
  const realign = vi.fn();
  const clock = new LiveClock((probe) => sent.push(probe), realign, now);
  const answer = (probe: Probe, offset = 100) => {
    const serverTime = (now() + probe.client_us) / 2 + offset;
    clock.reply({ type: 'clock', id: probe.id, client_us: probe.client_us,
      server_rx_us: serverTime, server_tx_us: serverTime }, now());
  };
  return { clock, sent, now, realign, answer };
}

it('applies the first probe at once and accepts the fifth response beyond 200 ms', () => {
  const { clock, sent, now, answer } = fixture();
  clock.start();
  vi.advanceTimersByTime(400);
  answer(sent[0], 900);
  expect(clock.estimate.read(now())?.offsetUs).toBe(900);
  vi.advanceTimersByTime(400);
  expect(sent).toHaveLength(5);
  // Pretend the other probes came back over a congested path. The fifth is best.
  vi.advanceTimersByTime(300);
  answer(sent[4], 100);
  for (const probe of sent.slice(1, 4)) answer(probe, 900);
  expect(clock.estimate.read(now())?.rttUs).toBe(300_000);
  // Then one at a time, 2.5 s from the one before: the server takes one every 2 s.
  vi.advanceTimersByTime(2_199);
  expect(sent).toHaveLength(5);
  vi.advanceTimersByTime(1);
  expect(sent).toHaveLength(6);
  vi.advanceTimersByTime(25_000);
  expect(sent).toHaveLength(16);
  clock.stop();
});

it('starts a fresh burst on visibility, uses no wall-clock jumps, and serializes throttled sends', () => {
  const { clock, sent, now, realign, answer } = fixture();
  clock.start();
  answer(sent[0], 70);
  vi.setSystemTime(Date.now() + 60_000);
  vi.advanceTimersByTime(200);
  expect(realign).not.toHaveBeenCalled();
  expect(clock.estimate.read(now())?.offsetUs).toBe(70);
  clock.wake();
  expect(realign).toHaveBeenCalledOnce();
  expect(sent).toHaveLength(3);
  expect(clock.estimate.read(now())).toBeNull();
  clock.stop();
});

it('handles a timer batch that wakes after all original probe deadlines', () => {
  const { clock, sent, now, realign, answer } = fixture();
  clock.start();
  vi.advanceTimersByTime(100); // The first timer is already scheduled.
  const nativeNow = performance.now.bind(performance);
  const slip = vi.spyOn(performance, 'now').mockImplementation(() => nativeNow() + 4_000);
  vi.advanceTimersByTime(100);
  expect(realign).toHaveBeenCalledOnce();
  expect(sent).toHaveLength(2); // Original first probe and one fresh probe.
  answer(sent[1], 22);
  expect(clock.estimate.read(now())?.offsetUs).toBe(22);
  vi.advanceTimersByTime(199);
  expect(sent).toHaveLength(2);
  vi.advanceTimersByTime(1);
  expect(sent).toHaveLength(3);
  clock.stop();
  slip.mockRestore();
});

it('replaces the provisional startup offset with the first burst’s quietest reply', () => {
  const { clock, sent, now, answer, realign } = fixture();
  clock.start();
  vi.advanceTimersByTime(600);
  answer(sent[0], 80_000);
  expect(clock.estimate.read(now())?.offsetUs).toBe(80_000);
  vi.advanceTimersByTime(200);
  for (const probe of sent.slice(1)) answer(probe, 1_000);
  expect(clock.estimate.read(now())?.offsetUs).toBe(1_000);
  expect(realign).not.toHaveBeenCalled();
  clock.stop();
});
