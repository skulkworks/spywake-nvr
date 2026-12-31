import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';
import { Arrivals, LINE, LinePressure } from '../src/lib/sw/stream-choice';

type Case = {
  what: string; sends: number; seconds: number;
  /** The longest time between two whole pictures, 4 s when left out. */
  keys?: number;
  /** Pictures a second in each sample while the tiles are on main, over and over, or once; `first` is for the first `bad` tiles (1) alone. */
  fps: number[]; once?: true; until?: number; first?: number[]; bad?: number; tiles?: number;
  /** Over how many connections the tiles (9) are spread, 3 when left out; `stalled` is for all tiles on the first of them, `going` for those on the last. */
  connections?: number; stalled?: number[]; going?: number[];
  /** All tiles are on one connection, and each goes over to one of two others at its time here, where `fps` of its pictures come. */
  moved?: { at: number[]; fps: number };
  /** The clock goes on by so much after this time, with nothing playing; `again` is what comes in the samples after it. */
  gap?: { at: number; seconds: number }; again?: number[];
  /** The small streams have too few pictures to be counted. */
  slow?: true;
  /** False for cameras on fewer connections than a grid that opens gets. */
  spread?: false;
  /** When the tiles change their stream together, in seconds: to the small ones, back to main, and so on. */
  changes: number[];
};
/** Pictures at the server, as [how many, microseconds between them]; of the next ones `lost` don't come and `came` do, in the 2 s that count, `after` seconds (10) from the first. */
type Counted = { what: string; sent: [number, number][]; lost?: number; came: number; after?: number; share: number | null };
/** The apps read the same file (`GridLineTests`). */
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/grid-line.json', import.meta.url), 'utf8')) as { numbers: typeof LINE; cases: Case[]; arrivals: Counted[] };

it('has the numbers the apps have', () => expect(LINE).toEqual(shared.numbers));

// Nine cameras in the grid from far away went up and down between 0 and 34 pictures a second, with stops in between.
it.each(shared.cases)('$what', ({ sends, seconds, keys, fps, once, until, first, bad = 1, tiles = 9, connections = 3, stalled, going, moved, gap, again, slow, spread, changes }) => {
  const line = new LinePressure();
  const seen: number[] = [];
  for (let at: number = LINE.sample, index = 0; at <= seconds; at += LINE.sample, index++) {
    const since = gap && at > gap.at ? Math.round((at - gap.at) / LINE.sample) - 1 : -1, now = at + (since >= 0 ? gap!.seconds : 0);
    const over = line.limited || (until !== undefined && at > until) || (once === true && index >= fps.length);
    const share = (list: number[]) => (since >= 0 && again ? again[since] ?? sends : over ? sends : list[index % list.length]) / sends;
    const list = Array.from({ length: tiles }, (_, tile) => {
      const connection = moved ? (at >= (moved.at[tile] ?? Infinity) ? 1 + tile % 2 : 0) : tile % connections;
      return { id: String(tile), main: true, connection, share: moved && connection ? moved.fps / sends
        : share((tile < bad ? first : undefined) ?? (tile % connections === 0 ? stalled : tile % connections === connections - 1 ? going : undefined) ?? fps) };
    });
    if (line.observe(now, LINE.sample, keys ?? 4, slow && line.limited ? [] : list, spread)) seen.push(now);
  }
  expect(seen).toEqual(changes);
});

it.each(shared.arrivals)('counts pictures: $what', ({ sent, lost = 0, came, after = 10, share }) => {
  const arrivals = new Arrivals();
  let sequence = 0, at = 0, every = 50_000;
  const add = (count: number, now: number) => { for (let left = count; left > 0; left--) arrivals.add(sequence++, at += every, now); };
  for (const [count, apart] of sent) { every = apart; add(count, 0); }
  arrivals.take(2, 1);
  sequence += lost;
  at += lost * every;
  add(came, after);
  const counted = arrivals.take(2, after);
  if (share === null) expect(counted).toBeNull(); else expect(counted).toBeCloseTo(share, 1);
});

it('a new network starts afresh', () => {
  const line = new LinePressure();
  for (let at = 2; at <= 12; at += 2) line.observe(at, 2, 4, [{ id: 'a', main: true, connection: 1, share: 0.1 }, { id: 'b', main: true, connection: 2, share: 0.1 }]);
  expect(line.limited).toBe(true);
  line.reset();
  expect(line.limited).toBe(false);
});

it('adds nothing up across a break, as when a tab was hidden or the computer slept', () => {
  const line = new LinePressure();
  const observe = (at: number, seconds: number) => line.observe(at, seconds, 4, [1, 2].map((connection) => ({ id: String(connection), main: true, connection, share: 0.1 })));
  for (let at = 2; at <= 10; at += 2) observe(at, 2);
  observe(40, 30);
  for (let at = 42; at <= 50; at += 2) observe(at, 2);
  expect(line.limited).toBe(false);
});

it('leaves late pictures out of the decoder’s account only where they came unevenly, unless the whole grid falls short', () => {
  const line = new LinePressure();
  const tiles = (shares: number[]) => shares.map((share, index) => ({ id: String(index), main: true, connection: index % 2, share }));
  line.observe(2, 2, 4, tiles([0.1, 1, 0.1, 1]));
  expect(['0', '1', '2', '3'].map((id) => line.troubled(id))).toEqual([true, false, true, false]);
  line.observe(4, 2, 4, tiles([0.1, 0.1, 0.1, 0.1, 0.1, 1]));
  expect(line.troubled('5')).toBe(true);
});
