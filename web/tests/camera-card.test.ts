import { expect, it } from 'vitest';
import type { PlaybackStatus } from '../src/lib/sw/playback';
import { CARD_ANSWER_WAIT_MS, CARD_WINDOW_SLACK_US, CardPictures, type CardLane, type CardView } from '../src/ui/camera-card';
import { FakeClock } from './camera-fakes';

class FakeCardLane implements CardLane {
  scrubs: number[] = [];
  putAways = 0;
  constructor(readonly range = { start_us: 0, end_us: Number.MAX_SAFE_INTEGER }, readonly profile?: 'main' | 'sub') {}
  status: PlaybackStatus = {
    phase: 'opening', displayed: null, target: null, gap: null, gaps: [], error: '', rateQuarters: 4, achieved: 0,
    decoded: 0, preroll: 0, liveEdge: false, repaints: 0, boxes: 0, faint: 0, asked: null, positioned: 0, afterPause: null,
  };
  private listener?: (status: PlaybackStatus) => void;
  onStatus(listener: (status: PlaybackStatus) => void) {
    this.listener = listener;
    return () => { this.listener = undefined; };
  }
  get listening() { return this.listener !== undefined; }
  scrub(at: number) { this.scrubs.push(at); }
  putAway() { this.putAways++; }
  report(change: Partial<PlaybackStatus>) {
    this.status = { ...this.status, ...change };
    this.listener?.(this.status);
  }
  answer(asked: number, ptsUs: number | null = asked, change: Partial<PlaybackStatus> = {}) {
    this.report({ phase: 'paused', asked, displayed: ptsUs === null ? null : { ptsUs, sequence: 1 }, ...change });
  }
}

function fixture() {
  const clock = new FakeClock();
  const views: CardView[] = [];
  const card = new CardPictures(clock, (view) => views.push(view));
  return { clock, views, card };
}

it('makes its lane on the first scrub, and asks once it is made', () => {
  const { card } = fixture();
  expect(card.view.lane).toBeNull();
  card.scrub(null);
  expect(card.view.lane).toBeNull();
  card.scrub(1_000);
  expect(card.view.lane).toBe(1);
  const lane = new FakeCardLane();
  card.attach(lane);
  expect(lane.scrubs).toEqual([1_000]);
  expect(card.readout()).toMatchObject({ asked: 1, answered: 0, inFlight: 1 });
});

it('keeps one scrub in flight and asks for the newest position when it is answered', () => {
  const { card } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  card.scrub(2_000);
  card.scrub(3_000);
  card.scrub(4_000);
  expect(lane.scrubs).toEqual([1_000]);
  // Still positioning, or an answer to something else: not this scrub's.
  lane.report({ phase: 'positioning', asked: 1_000 });
  lane.answer(500);
  expect(lane.scrubs).toEqual([1_000]);
  lane.answer(1_000, 900);
  expect(card.view).toMatchObject({ pictureUs: 900, noPicture: false });
  expect(lane.scrubs).toEqual([1_000, 4_000]);
  expect(card.readout()).toMatchObject({ asked: 2, answered: 1, coalesced: 2, inFlight: 1 });
  lane.answer(4_000, 3_500);
  expect(card.readout()).toMatchObject({ asked: 2, answered: 2, inFlight: 0, pictureUs: 3_500 });
  // The same time again brings the same picture: nothing is asked.
  card.scrub(4_000);
  expect(lane.scrubs).toHaveLength(2);
});

it('says there is no picture when the answer is a gap around the time, or never comes', () => {
  const { card, clock } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: 500, end_us: 1_500 };
  lane.answer(1_000, 1_500, { gap, gaps: [gap] });
  expect(card.view).toMatchObject({ pictureUs: null, noPicture: true });
  card.scrub(2_000);
  lane.answer(2_000, 1_990);
  expect(card.view).toMatchObject({ pictureUs: 1_990, noPicture: false });
  card.scrub(3_000);
  expect(card.timers).toBe(1);
  clock.advance(CARD_ANSWER_WAIT_MS);
  expect(card.view).toMatchObject({ pictureUs: null, noPicture: true });
  expect(card.readout()).toMatchObject({ answered: 3, inFlight: 0 });
  expect(card.timers).toBe(0);
});

it('lets the lane go on close once the scrub in flight is answered, and makes a new one on the next scrub', () => {
  const { card } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  card.close();
  // The scrub asked for is still in flight (its socket may still be connecting): the lane stays until it is answered.
  expect(card.view.lane).toBe(1);
  expect(lane.listening).toBe(true);
  lane.answer(1_000);
  expect(card.view).toEqual({ lane: null, pictureUs: null, noPicture: false });
  expect(lane.listening).toBe(false);
  expect(card.timers).toBe(0);
  card.scrub(1_000);
  expect(card.view.lane).toBe(2);
  const next = new FakeCardLane();
  card.attach(next);
  expect(next.scrubs).toEqual([1_000]);
  card.dispose();
  card.scrub(5_000);
  expect(card.view.lane).toBeNull();
  expect(next.listening).toBe(false);
});

it('lets the lane go at once on close with nothing in flight, and after the wait when the answer never comes', () => {
  const { card, clock } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  lane.answer(1_000);
  card.close();
  expect(card.view.lane).toBeNull();
  expect(lane.listening).toBe(false);
  card.scrub(2_000);
  const next = new FakeCardLane();
  card.attach(next);
  card.close();
  expect(card.view.lane).toBe(2);
  clock.advance(CARD_ANSWER_WAIT_MS);
  expect(card.view.lane).toBeNull();
  expect(card.timers).toBe(0);
});

it('a scrub while closing keeps the lane, and dispose lets it go at once', () => {
  const { card } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  card.close();
  card.scrub(2_000);
  lane.answer(1_000);
  expect(card.view.lane).toBe(1);
  expect(lane.scrubs).toEqual([1_000, 2_000]);
  card.close();
  card.dispose();
  expect(card.view.lane).toBeNull();
  expect(lane.listening).toBe(false);
  expect(card.timers).toBe(0);
});

it('a detached lane in flight asks again on the next lane', () => {
  const { card } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  card.detach(new FakeCardLane());
  expect(lane.listening).toBe(true);
  card.detach(lane);
  expect(card.readout().inFlight).toBe(0);
  const next = new FakeCardLane();
  card.attach(next);
  expect(next.scrubs).toEqual([1_000]);
});

it('lets the lane go when its canvas goes during a close waiting for an answer, and makes none until the next scrub', () => {
  const { card } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  card.close();
  expect(card.view.lane).toBe(1);
  // The session ends or the dock goes before the answer: the canvas and its lane go.
  card.detach(lane);
  expect(card.view).toEqual({ lane: null, pictureUs: null, noPicture: false });
  expect(card.timers).toBe(0);
  card.scrub(null);
  expect(card.view.lane).toBeNull();
  card.scrub(2_000);
  expect(card.view.lane).toBe(2);
  const next = new FakeCardLane();
  card.attach(next);
  expect(next.scrubs).toEqual([2_000]);
});

it('lets the lane go at once on suspend, even with a scrub in flight', () => {
  const { card } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  card.suspend();
  expect(card.view.lane).toBeNull();
  expect(lane.listening).toBe(false);
  expect(card.timers).toBe(0);
  expect(card.wantedUs).toBeNull();
});

it('makes a new lane around a scrub outside the lane’s range, once the scrub in flight is answered', () => {
  const { card } = fixture();
  card.scrub(5_000);
  expect(card.wantedUs).toBe(5_000);
  const lane = new FakeCardLane({ start_us: 4_000, end_us: 9_000 });
  card.attach(lane);
  card.scrub(2_000);
  expect(card.view.lane).toBe(1);
  lane.answer(5_000);
  // Nothing in flight now: the new time is outside the range, so a new lane is asked for, around it.
  expect(card.view.lane).toBe(2);
  expect(card.wantedUs).toBe(2_000);
  expect(lane.listening).toBe(false);
  expect(lane.scrubs).toEqual([5_000]);
  const next = new FakeCardLane({ start_us: 1_000, end_us: 9_000 });
  card.attach(next);
  expect(next.scrubs).toEqual([2_000]);
});

it('shows a picture only while dragged: the drag’s end takes it away, a late answer is not shown, and the next drag asks again', () => {
  const { card } = fixture();
  card.scrub(1_000);
  const lane = new FakeCardLane();
  card.attach(lane);
  lane.answer(1_000, 900);
  expect(card.view).toEqual({ lane: 1, pictureUs: 900, noPicture: false });
  expect(lane.putAways).toBe(0);
  card.scrub(null);
  // The lane stays for the next drag; the card (a hover card now) has no picture, and the lane lets its frame go.
  expect(card.view).toEqual({ lane: 1, pictureUs: null, noPicture: false });
  expect(lane.putAways).toBe(1);
  // A drag that ends with a scrub in flight: its answer is not shown.
  card.scrub(2_000);
  expect(lane.scrubs).toEqual([1_000, 2_000]);
  card.scrub(null);
  expect(lane.putAways).toBe(2);
  lane.answer(2_000, 1_900);
  expect(card.view).toEqual({ lane: 1, pictureUs: null, noPicture: false });
  // The late answer's picture, drawn on the hidden canvas, is let go too.
  expect(lane.putAways).toBe(3);
  expect(card.readout()).toMatchObject({ inFlight: 0, asked: 2, answered: 2 });
  // The next drag at the same time asks again, and shows its answer.
  card.scrub(2_000);
  expect(lane.scrubs).toEqual([1_000, 2_000, 2_000]);
  lane.answer(2_000, 1_900, { decoded: 1 });
  expect(card.view.pictureUs).toBe(1_900);
});

it('shows the main stream’s key picture where the sub stream has no footage, on a lane of the main stream', () => {
  const clock = new FakeClock();
  const views: CardView[] = [];
  // The main stream recorded all along; the sub stream only from 5 000 (footage from before it followed the cues).
  const card = new CardPictures(clock, (view) => views.push(view), (stream, t) => stream === 'main' || t >= 5_000);
  card.scrub(1_000);
  expect(card.view.lane).toBe(1);
  expect(card.stream).toBe('main');
  const main = new FakeCardLane(undefined, 'main');
  card.attach(main);
  expect(main.scrubs).toEqual([1_000]);
  main.answer(1_000, 900);
  expect(card.view).toEqual({ lane: 1, pictureUs: 900, noPicture: false });
  card.scrub(2_000);
  main.answer(2_000, 1_900);
  expect(main.scrubs).toEqual([1_000, 2_000]);
  // On to where the sub stream has footage: a new lane, the sub stream's, in place of the main one.
  card.scrub(6_000);
  expect(card.view).toEqual({ lane: 2, pictureUs: null, noPicture: false });
  expect(card.stream).toBe('sub');
  const sub = new FakeCardLane(undefined, 'sub');
  card.attach(sub);
  expect(main.listening).toBe(false);
  expect(sub.scrubs).toEqual([6_000]);
  sub.answer(6_000, 5_950);
  expect(card.view).toEqual({ lane: 2, pictureUs: 5_950, noPicture: false });
  expect(views.some((v) => v.noPicture)).toBe(false);
});

it('asks the main stream where the sub lane answers with a gap, remembers the gap, and says there is no picture only where neither has one', () => {
  const clock = new FakeClock();
  const views: CardView[] = [];
  const card = new CardPictures(clock, (view) => views.push(view), () => true);
  card.scrub(1_000);
  expect(card.stream).toBe('sub');
  const sub = new FakeCardLane(undefined, 'sub');
  card.attach(sub);
  const subGap = { type: 'gap' as const, request: 2, lane: 1, start_us: 500, end_us: 1_500 };
  sub.answer(1_000, 1_500, { gap: subGap, gaps: [subGap] });
  // The sub stream has nothing here: the main stream's lane asks for the same time, with no "no picture" between.
  expect(card.view).toEqual({ lane: 2, pictureUs: null, noPicture: false });
  expect(card.stream).toBe('main');
  const main = new FakeCardLane(undefined, 'main');
  card.attach(main);
  expect(main.scrubs).toEqual([1_000]);
  main.answer(1_000, 950);
  expect(card.view).toEqual({ lane: 2, pictureUs: 950, noPicture: false });
  // Inside the sub stream's gap the main lane is asked at once.
  card.scrub(1_200);
  expect(main.scrubs).toEqual([1_000, 1_200]);
  // Neither stream has a picture here: the card says so, on the lane it has.
  const mainGap = { type: 'gap' as const, request: 3, lane: 2, start_us: 1_100, end_us: 1_300 };
  main.answer(1_200, 1_300, { gap: mainGap, gaps: [mainGap] });
  expect(card.view).toEqual({ lane: 2, pictureUs: null, noPicture: true });
  expect(views.filter((v) => v.noPicture)).toHaveLength(1);
  // Past the sub stream's gap: its lane again, and the old lane's "no picture" goes with it while the new one loads.
  card.scrub(2_000);
  expect(card.view).toEqual({ lane: 3, pictureUs: null, noPicture: false });
  expect(card.stream).toBe('sub');
  // Let go (live), the gaps are forgotten: the next drag tries the sub stream first again.
  card.close();
  card.scrub(1_000);
  expect(card.stream).toBe('sub');
});

it('asks the main stream where the server refuses the sub scrub for want of footage (range_gap, no Gap notice)', () => {
  const clock = new FakeClock();
  const views: CardView[] = [];
  const card = new CardPictures(clock, (view) => views.push(view), () => true);
  card.scrub(1_000);
  const sub = new FakeCardLane(undefined, 'sub');
  card.attach(sub);
  // Refused, with the status's `asked` still an older scrub's: the refusal names this one.
  sub.report({ phase: 'paused', asked: null, error: 'No footage here.', refused: { asked: 1_000, code: 'range_gap' } });
  expect(card.view).toEqual({ lane: 2, pictureUs: null, noPicture: false });
  expect(card.stream).toBe('main');
  const main = new FakeCardLane(undefined, 'main');
  card.attach(main);
  expect(main.scrubs).toEqual([1_000]);
  main.answer(1_000, 980);
  expect(card.view).toEqual({ lane: 2, pictureUs: 980, noPicture: false });
  expect(views.some((v) => v.noPicture)).toBe(false);
  // Another refusal (not for want of footage) is not taken for a gap: the wait ends it, as before.
  const other = new CardPictures(clock, () => {}, () => true);
  other.scrub(3_000);
  const lane = new FakeCardLane(undefined, 'sub');
  other.attach(lane);
  lane.report({ phase: 'paused', refused: { asked: 3_000, code: 'rate_limited' } });
  expect(other.view).toMatchObject({ lane: 1, noPicture: false });
  clock.advance(CARD_ANSWER_WAIT_MS);
  expect(other.view).toMatchObject({ lane: 1, noPicture: true });
});

it('asks a fresh lane of the same stream once when a scrub is refused past its lane’s recording window, and falls back only if that is refused too', () => {
  const clock = new FakeClock();
  let now = 1_000_000_000;
  const card = new CardPictures(clock, () => {}, () => true, () => now);
  card.scrub(now - 60_000_000);
  const old = new FakeCardLane(undefined, 'sub');
  // The lane is made now: its window ends about here.
  card.attach(old);
  old.answer(now - 60_000_000, now - 60_500_000);
  // Later, scrubbed to a time after the lane was made: refused for want of footage in its window.
  now += 40_000_000;
  const late = now - 5_000_000;
  card.scrub(late);
  expect(old.scrubs.at(-1)).toBe(late);
  old.report({ phase: 'paused', refused: { asked: late, code: 'range_gap' } });
  // A fresh lane of the same stream, asking the same time; nothing said meanwhile.
  expect(card.view).toEqual({ lane: 2, pictureUs: null, noPicture: false });
  expect(card.stream).toBe('sub');
  const fresh = new FakeCardLane(undefined, 'sub');
  card.attach(fresh);
  expect(old.listening).toBe(false);
  expect(fresh.scrubs).toEqual([late]);
  fresh.answer(late, late - 300_000);
  expect(card.view).toEqual({ lane: 2, pictureUs: late - 300_000, noPicture: false });
  expect(card.stream).toBe('sub');

  // The fresh lane refused as well (newly made, so the sub stream has nothing there): the main stream, as before.
  now += 40_000_000;
  const later = now - 2_000_000;
  card.scrub(later);
  fresh.report({ phase: 'paused', refused: { asked: later, code: 'range_gap' } });
  expect(card.view.lane).toBe(3);
  expect(card.stream).toBe('sub');
  const again = new FakeCardLane(undefined, 'sub');
  card.attach(again);
  expect(again.scrubs).toEqual([later]);
  again.report({ phase: 'paused', refused: { asked: later, code: 'range_gap' } });
  expect(card.view).toEqual({ lane: 4, pictureUs: null, noPicture: false });
  expect(card.stream).toBe('main');
});

it('falls back to the other stream at once for a refusal inside the lane’s recording window', () => {
  const clock = new FakeClock();
  const now = 1_000_000_000;
  const card = new CardPictures(clock, () => {}, () => true, () => now);
  // Older than the lane by more than the slack: inside its window, so the sub stream has no footage there.
  const at = now - CARD_WINDOW_SLACK_US - 1;
  card.scrub(at);
  const sub = new FakeCardLane(undefined, 'sub');
  card.attach(sub);
  sub.report({ phase: 'paused', refused: { asked: at, code: 'range_gap' } });
  expect(card.view.lane).toBe(2);
  expect(card.stream).toBe('main');
  // Within the slack of the lane's making: taken as past the window (the newest seconds may not have been stored yet).
  const edge = new CardPictures(clock, () => {}, () => true, () => now);
  edge.scrub(now - CARD_WINDOW_SLACK_US);
  const lane = new FakeCardLane(undefined, 'sub');
  edge.attach(lane);
  lane.report({ phase: 'paused', refused: { asked: now - CARD_WINDOW_SLACK_US, code: 'range_gap' } });
  expect(edge.view.lane).toBe(2);
  expect(edge.stream).toBe('sub');
});

it('takes a Gap notice past the lane’s recording window as the window’s end too: a fresh lane of the same stream, then the other stream', () => {
  const clock = new FakeClock();
  let now = 1_000_000_000;
  const card = new CardPictures(clock, () => {}, () => true, () => now);
  card.scrub(now - 40_000_000);
  const old = new FakeCardLane(undefined, 'sub');
  card.attach(old);
  old.answer(now - 40_000_000);
  const made = now;
  // As the server answers near now: a gap from about when the lane was made to the end of its range.
  now += 20_000_000;
  const late = now - 10_000_000;
  card.scrub(late);
  const pastWindow = { type: 'gap' as const, request: 3, lane: 1, start_us: made + 30_000, end_us: made + 600_000_000 };
  old.answer(late, null, { gap: pastWindow, gaps: [pastWindow] });
  expect(card.view).toEqual({ lane: 2, pictureUs: null, noPicture: false });
  expect(card.stream).toBe('sub');
  const fresh = new FakeCardLane(undefined, 'sub');
  card.attach(fresh);
  expect(fresh.scrubs).toEqual([late]);
  // The fresh lane has no footage there either: the main stream.
  const still = { type: 'gap' as const, request: 4, lane: 2, start_us: late - 1_000_000, end_us: now };
  fresh.answer(late, null, { gap: still, gaps: [still] });
  expect(card.view.lane).toBe(3);
  expect(card.stream).toBe('main');

  // A Gap notice inside the window: the main stream at once.
  const inside = new CardPictures(clock, () => {}, () => true, () => now);
  const at = now - CARD_WINDOW_SLACK_US - 1;
  inside.scrub(at);
  const sub = new FakeCardLane(undefined, 'sub');
  inside.attach(sub);
  const hole = { type: 'gap' as const, request: 2, lane: 1, start_us: at - 1_000, end_us: at + 1_000 };
  sub.answer(at, null, { gap: hole, gaps: [hole] });
  expect(inside.view.lane).toBe(2);
  expect(inside.stream).toBe('main');
});
