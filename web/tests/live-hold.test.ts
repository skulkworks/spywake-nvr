import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { BEHIND_AFTER_US, HOLD_CAP_US, HoldNeed, LiveHold, LOST_TRACK_US, PictureNeed } from '../src/lib/sw/live-hold';

const MS = 1_000;
const SEC = 1_000_000;

/** The hold of a view of one lane, with that lane's Timing and lags. */
class LaneHold extends LiveHold {
  private readonly lane = new HoldNeed();
  timing(periodUs: number, delayUs: number) {
    this.lane.timing(periodUs, delayUs);
    this.follow(this.lane, 0);
  }
  observe(lagUs: number, now?: number) {
    this.lane.observe(lagUs, now ?? 0);
    if (now !== undefined) this.check(now);
  }
}

/** A hold for a view drawing boxes, held, with Timing given and its first picture shown at 0. */
function holding(periodUs: number, delayUs: number) {
  const hold = new LaneHold();
  hold.timing(periodUs, delayUs);
  hold.set(true, true);
  hold.restart(0);
  return hold;
}

describe('the live hold', () => {
  it('starts from Timing (period + delay) and rises to it at 150 ms a second, never a jump', () => {
    const hold = holding(100 * MS, 120 * MS);
    expect(hold.value).toBe(0);
    expect(hold.target).toBe(220 * MS);
    expect(hold.advance(500 * MS)).toBe(75 * MS);
    expect(hold.advance(1 * SEC)).toBe(150 * MS);
    // From 0 to 220 ms takes 1.47 s; then it stays.
    expect(hold.advance(1_400 * MS)).toBe(210 * MS);
    expect(hold.advance(2 * SEC)).toBe(220 * MS);
    expect(hold.advance(5 * SEC)).toBe(220 * MS);
  });

  it('says whether what boxes need was measured from arrivals or is only Timing’s estimate', () => {
    const hold = holding(100 * MS, 120 * MS);
    expect(hold.measured).toBe(false);
    hold.observe(90 * MS);
    expect(hold.measured).toBe(true);
    // A new Timing seeds the estimate again: nothing measured since.
    hold.timing(100 * MS, 120 * MS);
    expect(hold.measured).toBe(false);
  });

  it('adapts to the lag it observes (95th percentile), slowly once settled', () => {
    const hold = holding(100 * MS, 50 * MS);
    for (let n = 0; n < 8; n++) hold.observe(80 * MS);
    expect(hold.target).toBe(180 * MS);
    expect(hold.advance(2 * SEC)).toBe(180 * MS);
    // Settled: a later rise in lag is followed at 10 ms a second.
    for (let n = 0; n < 128; n++) hold.observe(120 * MS);
    expect(hold.target).toBe(220 * MS);
    expect(hold.advance(3 * SEC)).toBe(190 * MS);
    expect(hold.advance(7 * SEC)).toBe(220 * MS);
  });

  it('never exceeds what the view’s decoded memory carries, and says the boxes are behind when that is too little', () => {
    const hold = holding(100 * MS, 120 * MS);
    hold.room(150 * MS);
    expect(hold.target).toBe(150 * MS);
    expect(hold.advance(2 * SEC)).toBe(150 * MS);
    expect(hold.behind(2 * SEC, null)).toBeNull();
    expect(hold.behind(3 * SEC, null)).toBe(220 * MS);
    // Less room (more tiles open): the hold drops to it at once, so no queued picture waits past its place.
    hold.room(90 * MS);
    expect(hold.value).toBe(90 * MS);
    // Room again: back to what the boxes need, and no longer behind.
    hold.room(Infinity);
    expect(hold.advance(4 * SEC)).toBe(220 * MS);
    expect(hold.behind(4 * SEC, null)).toBeNull();
  });

  it('never exceeds 0.4 s, however slow analysis is', () => {
    const hold = holding(100 * MS, 500 * MS);
    expect(hold.needed).toBe(600 * MS);
    expect(hold.target).toBe(HOLD_CAP_US);
    expect(hold.advance(10 * SEC)).toBe(HOLD_CAP_US);
    // A slow detector (two a second) is capped the same.
    const slow = holding(500 * MS, 50 * MS);
    expect(slow.advance(10 * SEC)).toBe(HOLD_CAP_US);
  });

  it('is none when boxes are not drawn, or drawn without the hold, and falls at 150 ms a second when they go', () => {
    const hold = holding(100 * MS, 120 * MS);
    expect(hold.advance(2 * SEC)).toBe(220 * MS);
    hold.set(false, false);
    expect(hold.target).toBe(0);
    expect(hold.advance(2_500 * MS)).toBe(145 * MS);
    expect(hold.advance(4 * SEC)).toBe(0);
    // Turned on again: it rises at 150 ms a second, settled or not.
    hold.set(true, true);
    expect(hold.advance(5 * SEC)).toBe(150 * MS);
    // Picture soonest: boxes drawn, nothing held.
    hold.set(true, false);
    expect(hold.target).toBe(0);
    const none = new LaneHold();
    none.timing(100 * MS, 120 * MS);
    none.restart(0);
    expect(none.advance(5 * SEC)).toBe(0);
  });

  it('holds nothing without analysis (a Timing of zero)', () => {
    const hold = holding(0, 0);
    hold.observe(300 * MS);
    expect(hold.needed).toBe(0);
    expect(hold.advance(5 * SEC)).toBe(0);
    expect(hold.behind(5 * SEC, null)).toBeNull();
  });

  it('starts again from nothing when a picture is shown at once, and keeps its value across a new Timing', () => {
    const hold = holding(100 * MS, 120 * MS);
    expect(hold.advance(2 * SEC)).toBe(220 * MS);
    hold.timing(100 * MS, 20 * MS);
    expect(hold.value).toBe(220 * MS);
    expect(hold.advance(2_500 * MS)).toBe(145 * MS);
    hold.restart(3 * SEC);
    expect(hold.value).toBe(0);
    expect(hold.advance(3_500 * MS)).toBe(75 * MS);
  });

  it('says boxes are behind once the hold they need has passed 0.4 s for a second, and how far', () => {
    const hold = holding(100 * MS, 450 * MS);
    expect(hold.behind(0, null)).toBeNull();
    expect(hold.behind(BEHIND_AFTER_US - 1, null)).toBeNull();
    expect(hold.behind(BEHIND_AFTER_US, null)).toBe(550 * MS);
    // Back under the cap: gone at once, and a second again before it shows.
    for (let n = 0; n < 128; n++) hold.observe(100 * MS);
    expect(hold.behind(1_500 * MS, null)).toBeNull();
    for (let n = 0; n < 128; n++) hold.observe(450 * MS);
    expect(hold.behind(2 * SEC, null)).toBeNull();
    expect(hold.behind(3 * SEC, null)).toBe(550 * MS);
    // Not drawing boxes: nothing to say.
    hold.set(false, false);
    expect(hold.behind(4 * SEC, null)).toBeNull();
  });

  // 1 January 2027: a quiet camera far away said "Boxes behind" for minutes. One look in four waited behind a 4K key picture.
  it('says nothing for the few boxes behind each large key picture, and forgets old lags', () => {
    const hold = holding(100 * MS, 50 * MS);
    for (let second = 0; second < 40; second++) hold.observe(second % 4 ? 100 * MS : SEC, second * SEC);
    expect(hold.needed).toBe(1_100 * MS);
    expect(hold.behind(40 * SEC, null)).toBeNull();
    for (let second = 40; second < 71; second++) hold.observe(100 * MS, second * SEC);
    expect(hold.needed).toBe(200 * MS);
    for (let second = 71; second < 90; second++) hold.observe(900 * MS, second * SEC);
    expect(hold.behind(90 * SEC, null)).toBe(1_000 * MS);
  });

  it('says boxes are behind when no sample comes for moving tracks for longer than the hold and a lost track', () => {
    const hold = holding(100 * MS, 120 * MS);
    hold.advance(2 * SEC);
    expect(hold.behind(2 * SEC, 300 * MS)).toBeNull();
    expect(hold.behind(2 * SEC, 220 * MS + LOST_TRACK_US)).toBeNull();
    expect(hold.behind(2 * SEC, 220 * MS + LOST_TRACK_US + 1)).toBe(220 * MS + LOST_TRACK_US + 1);
    // Without the hold (picture soonest) the same after the lost track's second.
    hold.set(true, false);
    hold.advance(4 * SEC);
    expect(hold.behind(4 * SEC, LOST_TRACK_US + 1)).toBe(LOST_TRACK_US + 1);
  });

  describe('counts real time over the cap', () => {
    it('counts genuine late records, even when every recent one is very late', () => {
      const hold = holding(100 * MS, 100 * MS);
      for (let n = 0; n < 128; n++) hold.observe(2_500 * MS, 0);
      expect(hold.needed).toBe(2_600 * MS);
      expect(hold.behind(0, null)).toBeNull();
      expect(hold.behind(BEHIND_AFTER_US, null)).toBe(2_600 * MS);
    });

    it('starts the second again when the need drops below the cap between two reads', () => {
      const hold = holding(100 * MS, 500 * MS);
      expect(hold.behind(0, null)).toBeNull();
      // Between reads: under the cap at 0.5 s, over it again at 0.6 s.
      for (let n = 0; n < 128; n++) hold.observe(50 * MS, 500 * MS);
      for (let n = 0; n < 128; n++) hold.observe(500 * MS, 600 * MS);
      expect(hold.behind(1_200 * MS, null)).toBeNull();
      expect(hold.behind(1_600 * MS, null)).toBe(600 * MS);
    });

    it('clears when the view stops presenting live pictures, and counts again from its next picture', () => {
      const hold = holding(100 * MS, 500 * MS);
      expect(hold.behind(0, null)).toBeNull();
      // Hidden, paused, or showing recorded footage: nothing to say, and no time counted.
      hold.idle();
      expect(hold.behind(2 * SEC, null)).toBeNull();
      expect(hold.behind(5 * SEC, 3_000 * MS)).toBeNull();
      hold.restart(5 * SEC);
      expect(hold.behind(5_500 * MS, null)).toBeNull();
      expect(hold.behind(6 * SEC, null)).toBe(600 * MS);
    });
  });
});

// The apps have the same rule, held to the same numbers (`SlowLineTests`). The pictures themselves are played in `live-engine.test.ts`.
describe('the hold for a slow line', () => {
  type Rule = { name: string; usual: number; late: [number, number][]; needed: [number, number][] };
  const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/slow-line.json', import.meta.url), 'utf8')) as { rule: Rule[] };

  it.each(shared.rule)('is what happened twice lately: $name', ({ usual, late, needed }) => {
    const need = new PictureNeed();
    const lates = new Map(late);
    const asked = [...needed];
    for (let now = 0; now <= needed.at(-1)![0]; now += 50) {
      need.observe((lates.get(now) ?? usual) * MS, now * MS);
      while (asked.length && asked[0][0] <= now) expect([now, need.needed]).toEqual([now, asked.shift()![1] * MS]);
    }
  });

  /** One whose pictures come a second late every 4 s, with boxes or without. */
  function slow(boxes: boolean, exact = true) {
    const hold = new LiveHold(), pictures = new PictureNeed();
    for (let now = 0; now <= 5_000; now += 50) pictures.observe((now % 4_000 === 1_000 ? 1_000 : 70) * MS, now * MS);
    hold.follow(new HoldNeed(), 0, pictures);
    hold.set(boxes, exact);
    return { hold, pictures };
  }

  it('takes the delay of a late picture, where it stood still anyway, and goes back slowly, whatever decoded memory carries', () => {
    const { hold, pictures } = slow(false);
    hold.restart(0);
    hold.room(200 * MS);
    expect(hold.advance(10 * MS, 1_000 * MS)).toBe(1_000 * MS);
    expect(hold.forLine).toBe(true);
    hold.room(200 * MS);
    expect(hold.advance(1 * SEC, 70 * MS)).toBe(1_100 * MS);
    pictures.clear();
    expect(hold.advance(2 * SEC)).toBe(950 * MS);
    expect(hold.forLine).toBe(true);
    expect(hold.advance(9 * SEC)).toBe(0);
    hold.advance(9 * SEC);
    expect(hold.forLine).toBe(false);
  });

  it('shows the first picture at once, goes no further than compressed memory carries, and is none with Picture soonest', () => {
    const { hold } = slow(true);
    hold.restart(0, 300 * MS);
    expect(hold.value).toBe(300 * MS);
    hold.advance(10 * MS, 1_000 * MS);
    hold.lineRoom(600 * MS);
    expect(hold.value).toBe(600 * MS);
    const soonest = slow(true, false).hold;
    soonest.restart(0, 1_000 * MS);
    expect(soonest.advance(5 * SEC, 1_000 * MS)).toBe(0);
  });

  it('has the boxes late only past the picture that is shown', () => {
    const { hold, pictures } = slow(true);
    const need = new HoldNeed();
    need.timing(100 * MS, 700 * MS);
    hold.follow(need, 0, pictures);
    hold.restart(0, 1_100 * MS);
    hold.advance(0, 1_100 * MS);
    hold.advance(1 * SEC);
    expect(hold.value).toBe(1_100 * MS);
    expect(hold.behind(3 * SEC, null)).toBeNull();
    need.timing(100 * MS, 1_200 * MS);
    hold.check(3 * SEC);
    expect(hold.behind(3 * SEC + BEHIND_AFTER_US, null)).toBe(1_300 * MS);
  });
});
