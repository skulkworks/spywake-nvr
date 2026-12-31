import { describe, expect, it } from 'vitest';
import type { TilePlace } from '../src/lib/sw/decoder';
import type { LastPicture } from '../src/lib/sw/media-protocol';
import type { LiveChange, LiveStats } from '../src/lib/sw/live';
import {
  GridPictures, inGridArea, StartQueue, VIEW_THRESHOLDS,
  type Clock, type PictureClient, type StreamsHealth, type ViewReport,
} from '../src/ui/grid-pictures';

/** A clock that moves only when told; timers run in time order. */
class FakeClock implements Clock {
  time = 0;
  private timers: { at: number; run: () => void; id: number }[] = [];
  private issued = 0;
  now() { return this.time; }
  after(ms: number, run: () => void) {
    const id = ++this.issued;
    this.timers.push({ at: this.time + ms, run, id });
    return () => { this.timers = this.timers.filter((timer) => timer.id !== id); };
  }
  advance(ms: number) {
    const end = this.time + ms;
    for (;;) {
      this.timers.sort((a, b) => a.at - b.at || a.id - b.id);
      const next = this.timers[0];
      if (!next || next.at > end) break;
      this.timers.shift();
      this.time = next.at;
      next.run();
    }
    this.time = end;
  }
  get pending() { return this.timers.length; }
}

function queue(order: string[]) {
  const started: string[] = [];
  const q = new StartQueue((id) => started.push(id));
  q.setOrder(order);
  return { started, q };
}

describe('which tiles start, and in what order', () => {
  it('starts tiles added together at once, in the order drawn and not the order given', () => {
    const { started, q } = queue(['c', 'a', 'd', 'b']);
    q.add('a', 'b', 'c', 'd');
    expect(started).toEqual(['c', 'a', 'd', 'b']);
  });

  it('puts a tile that is not in the order drawn after those that are', () => {
    const { started, q } = queue(['a', 'b']);
    q.add('x', 'b', 'a');
    expect(started).toEqual(['a', 'b', 'x']);
  });

  it('starts nothing while held (a hidden tab), nor a tile removed meanwhile, and the rest in the order then drawn', () => {
    const { started, q } = queue(['a', 'b', 'c']);
    q.hold(true);
    q.add('a', 'b', 'c');
    q.remove('b');
    expect(q.has('b')).toBe(false);
    q.setOrder(['c', 'b', 'a']);
    expect(started).toEqual([]);
    q.hold(false);
    expect(started).toEqual(['c', 'a']);
  });

  it('goes on with the tiles waiting after one whose start throws', () => {
    const started: string[] = [];
    const q = new StartQueue((id) => {
      if (id === 'a') throw new Error('no canvas');
      started.push(id);
    });
    q.setOrder(['a', 'b', 'c']);
    expect(() => q.add('a', 'b', 'c')).toThrow('no canvas');
    expect(started).toEqual(['b', 'c']);
  });

  it('starts a tile that a start adds in its turn', () => {
    const started: string[] = [];
    const q: StartQueue = new StartQueue((id) => {
      started.push(id);
      if (id === 'a') q.add('z');
    });
    q.setOrder(['a', 'b', 'z']);
    q.add('a', 'b');
    expect(started).toEqual(['a', 'b', 'z']);
  });
});

describe('which tiles are in the grid area', () => {
  it('counts a tile in view only when some of it overlaps the area, not when it only touches an edge', () => {
    expect(inGridArea({ isIntersecting: false, intersectionRatio: 0 })).toBe(false);
    // Flush against the area's bottom edge, or at the top of an area measuring zero: intersecting, with no overlap.
    expect(inGridArea({ isIntersecting: true, intersectionRatio: 0 })).toBe(false);
    expect(inGridArea({ isIntersecting: true, intersectionRatio: 0.004 })).toBe(true);
    expect(inGridArea({ isIntersecting: true, intersectionRatio: 1 })).toBe(true);
  });

  // The observer reports a target only when its threshold index or whether it intersects changes (the Intersection
  // Observer specification, "run the update intersection observations steps"). This is that rule.
  const thresholdIndex = (thresholds: readonly number[], ratio: number) => {
    const index = thresholds.findIndex((threshold) => threshold > ratio);
    return index === -1 ? thresholds.length : index;
  };
  const reported = (thresholds: readonly number[], before: { isIntersecting: boolean; ratio: number }, after: { isIntersecting: boolean; ratio: number }) =>
    thresholdIndex(thresholds, before.ratio) !== thresholdIndex(thresholds, after.ratio) || before.isIntersecting !== after.isIntersecting;

  it('is told when a tile that only touched the edge comes to overlap the area by a pixel', () => {
    const touching = { isIntersecting: true, ratio: 0 };
    // One pixel of a 166 × 94 tile, the smallest a tile is drawn (Fit all at 844 × 390), and two of a 694 × 390 one.
    for (const ratio of [1 / 94, 2 / 390]) {
      expect(reported(VIEW_THRESHOLDS, touching, { isIntersecting: true, ratio }), `ratio ${ratio}`).toBe(true);
      // With 0 alone, the case the threshold is there for: nothing would be reported and the tile would stay out of view.
      expect(reported([0], touching, { isIntersecting: true, ratio })).toBe(false);
    }
    expect(reported(VIEW_THRESHOLDS, { isIntersecting: false, ratio: 0 }, touching)).toBe(true);
    expect(reported(VIEW_THRESHOLDS, { isIntersecting: true, ratio: 0.5 }, touching)).toBe(true);
  });
});

type FakeClient = PictureClient & {
  id: string; canvas: object; start?: TilePlace; calls: string[]; first: number | null; health?: StreamsHealth;
  listeners: Set<(change: LiveChange) => void>;
  /** As the worker reports a picture drawn, `at` ms after the view started; the first one is told to listeners. */
  draw(at: number): void;
};

function grid(options: { watched?: boolean; visible?: boolean; failing?: string[] } = {}) {
  const clock = new FakeClock();
  const clients: FakeClient[] = [];
  const firsts: string[] = [];
  const lost: string[] = [];
  const last: [string, unknown][] = [];
  const unplayable: [string, unknown][] = [];
  const failures: string[] = [];
  const attempts: string[] = [];
  let report: ViewReport | undefined;
  const watched = new Set<object>();
  let disconnected = false;
  const pictures = new GridPictures({
    clock,
    visible: options.visible ?? true,
    open: (id, canvas, start) => {
      attempts.push(id);
      if (options.failing?.includes(id)) throw new Error('The canvas was already handed over.');
      const client: FakeClient = {
        id, canvas, calls: [], first: null, pageWorkMs: 0, listeners: new Set(),
        stats: () => [{ firstMs: client.first } as LiveStats],
        onChange: (listener) => {
          client.listeners.add(listener);
          if (client.first !== null) listener({ kind: 'first-picture', index: 0 });
          return () => client.listeners.delete(listener);
        },
        draw: (at) => {
          const first = client.first === null;
          client.first ??= at;
          if (first) for (const listener of client.listeners) listener({ kind: 'first-picture', index: 0 });
        },
        pause: (index) => client.calls.push(`pause ${index}`),
        resume: (index) => client.calls.push(`resume ${index}`),
        updateHealth: (index, value) => { client.calls.push(`health ${index}`); client.health = value; },
        close: (last) => { client.calls.push('close'); last?.(`${id}’s last` as unknown as LastPicture); },
        start,
        place: (index, place, framing) => client.calls.push(`place ${index} ${place.view ? [place.view.x, place.view.y, place.view.w, place.view.h].join(' ') : 'all'} on ${place.size.width}×${place.size.height} of ${place.picture.width}×${place.picture.height}${framing ? ', framing' : ''}`),
      };
      clients.push(client);
      return client;
    },
    watch: options.watched ? (callback) => {
      report = callback;
      return { observe: (tile) => watched.add(tile), unobserve: (tile) => watched.delete(tile), disconnect: () => { disconnected = true; } };
    } : undefined,
    last: (id, picture) => last.push([id, picture]),
    pictured: (id, value) => (value ? firsts : lost).push(id),
    unplayable: (id, streams) => unplayable.push([id, streams]),
    failed: (id) => failures.push(id),
  });
  const tiles = new Map<string, { tile: object; canvas: object; detach: () => void }>();
  const attach = (...ids: string[]) => {
    for (const id of ids) {
      const tile = { tile: id };
      const canvas = { canvas: id };
      tiles.set(id, { tile, canvas, detach: pictures.attach(id, canvas as unknown as HTMLCanvasElement, tile as unknown as Element) });
    }
  };
  const view = (inView: boolean, ...ids: string[]) => report!(ids.map((id) => ({ target: tiles.get(id)!.tile as Element, inView })));
  const opened = () => clients.map((client) => client.id);
  const client = (id: string) => clients.find((item) => item.id === id)!;
  return { clock, clients, firsts, lost, last, unplayable, failures, attempts, pictures, attach, view, opened, client, tiles, watched, disconnected: () => disconnected };
}

const ids = (count: number) => Array.from({ length: count }, (_, index) => `cam-${index + 1}`);

describe('the live view of each tile', () => {
  it('tells when neither of a tile’s streams can be played, and that it no longer can be once the tile goes', () => {
    const g = grid();
    g.pictures.setOrder(ids(1));
    g.attach('cam-1');
    const streams = [{ stream: 'main', codec: 'hevc', width: 3840, height: 2160, cause: 'browser' }, { stream: 'sub', codec: 'hevc', width: 640, height: 360, cause: 'browser' }] as const;
    for (const listener of g.client('cam-1').listeners) listener({ kind: 'unplayable', index: 0, streams });
    expect(g.unplayable).toEqual([['cam-1', streams]]);
    g.tiles.get('cam-1')!.detach();
    expect(g.unplayable).toEqual([['cam-1', streams], ['cam-1', null]]);
  });

  it('opens one view per tile on the tile’s own canvas, all at once in the order drawn', () => {
    const g = grid({ watched: true });
    g.pictures.setOrder(ids(3));
    g.attach(...ids(3));
    g.view(true, ...ids(3).reverse());
    expect(g.opened()).toEqual(ids(3));
    expect(g.clients.map((client) => client.canvas)).toEqual(ids(3).map((id) => g.tiles.get(id)!.canvas));
    expect(g.clients.every((client) => client.calls.length === 0)).toBe(true);
  });

  it('starts only the tiles in view, in the order drawn, and the others when they come into view', () => {
    const g = grid({ watched: true });
    g.pictures.setOrder(ids(16));
    g.attach(...ids(16));
    expect(g.watched.size).toBe(16);
    expect(g.opened()).toEqual([]);
    // As an IntersectionObserver reports: the first ten in view, in whatever order it lists them.
    g.view(true, ...ids(10).reverse());
    g.view(false, ...ids(16).slice(10));
    g.clock.advance(2_000);
    expect(g.opened()).toEqual(ids(10));
    // Scrolling down: the last six come into view, the first five leave it.
    g.view(true, ...ids(16).slice(10));
    g.view(false, ...ids(5));
    g.clock.advance(2_000);
    expect(g.opened()).toEqual(ids(16));
    expect(ids(5).map((id) => g.client(id).calls)).toEqual(ids(5).map(() => ['pause 0']));
    expect(ids(16).slice(5).map((id) => g.client(id).calls)).toEqual(ids(11).map(() => []));
    // Back up: the five resume on the same view and canvas, and the bottom six pause.
    g.view(true, ...ids(5));
    g.view(false, ...ids(16).slice(10));
    g.clock.advance(2_000);
    expect(g.clients.length).toBe(16);
    expect(ids(5).map((id) => g.client(id).calls)).toEqual(ids(5).map(() => ['pause 0', 'resume 0']));
    expect(ids(16).slice(10).map((id) => g.client(id).calls)).toEqual(ids(6).map(() => ['pause 0']));
    expect(ids(10).slice(5).map((id) => g.client(id).calls)).toEqual(ids(5).map(() => []));
  });

  it('pauses nothing twice and resumes nothing that is not paused', () => {
    const g = grid({ watched: true });
    g.attach('cam-1');
    g.view(true, 'cam-1');
    g.view(true, 'cam-1');
    g.view(false, 'cam-1');
    g.view(false, 'cam-1');
    g.view(true, 'cam-1');
    expect(g.client('cam-1').calls).toEqual(['pause 0', 'resume 0']);
    expect(g.pictures.readout()['cam-1']).toMatchObject({ started: true, paused: false, inView: true });
  });

  it('never opens a tile that left view while the tab was hidden, and opens it when it comes back', () => {
    const g = grid({ watched: true });
    g.pictures.setOrder(ids(3));
    g.attach(...ids(3));
    g.pictures.setVisible(false);
    g.view(true, ...ids(3));
    g.view(false, 'cam-3');
    g.pictures.setVisible(true);
    g.clock.advance(1_000);
    expect(g.opened()).toEqual(['cam-1', 'cam-2']);
    expect(g.pictures.readout()['cam-3']).toMatchObject({ started: false, startedAt: null, inView: false });
    g.view(true, 'cam-3');
    expect(g.opened()).toEqual(ids(3));
    expect(ids(3).map((id) => g.pictures.readout()[id].startedAt)).toEqual([0, 0, 1_000]);
  });

  it('opens a camera added later without touching any other tile’s view, and closes only the view of one removed', () => {
    const g = grid();
    g.pictures.setOrder(ids(3));
    g.attach(...ids(3));
    g.clock.advance(1_000);
    g.pictures.setOrder(ids(4));
    g.attach('cam-4');
    expect(g.opened()).toEqual(ids(4));
    g.tiles.get('cam-2')!.detach();
    g.pictures.setOrder(['cam-1', 'cam-3', 'cam-4']);
    expect(g.clients.map((client) => client.calls)).toEqual([[], ['close'], [], []]);
    expect(Object.keys(g.pictures.readout())).toEqual(['cam-1', 'cam-3', 'cam-4']);
    // The same canvas and tile attaching twice opens nothing more.
    const same = g.tiles.get('cam-1')!;
    g.pictures.attach('cam-1', same.canvas as HTMLCanvasElement, same.tile as Element);
    expect(g.clients.length).toBe(4);
    expect(g.client('cam-1').calls).toEqual([]);
  });

  it('lets a new canvas for a camera take the place of the old one: the old view closes once, the new one gets its picture', () => {
    const g = grid();
    g.attach('cam-1');
    const old = g.tiles.get('cam-1')!;
    g.client('cam-1').draw(100);
    expect(g.firsts).toEqual(['cam-1']);
    // A new canvas and tile for the same camera, before the old tile's cleanup has run.
    const canvas = { canvas: 'new' }, tile = { tile: 'new' };
    const detachNew = g.pictures.attach('cam-1', canvas as unknown as HTMLCanvasElement, tile as unknown as Element);
    expect(g.clients[0].calls).toEqual(['close']);
    expect(g.lost).toEqual(['cam-1']);
    expect(g.pictures.readout()['cam-1']).toMatchObject({ pictured: false });
    expect(g.clients.length).toBe(2);
    expect(g.clients[1].canvas).toBe(canvas);
    // The old tile's late cleanup does nothing: the old view is not closed again and the new one stays.
    old.detach();
    expect(g.clients[0].calls).toEqual(['close']);
    expect(g.clients[1].calls).toEqual([]);
    expect(g.lost).toEqual(['cam-1']);
    g.clients[1].draw(50);
    expect(g.firsts).toEqual(['cam-1', 'cam-1']);
    detachNew();
    expect(g.clients[1].calls).toEqual(['close']);
    expect(g.lost).toEqual(['cam-1', 'cam-1']);
  });

  it('keeps no health for a camera whose tile has gone, nor any after it is disposed', () => {
    const g = grid();
    const health = { main: {}, sub: {} } as unknown as StreamsHealth;
    g.attach('cam-1');
    g.pictures.setHealth('cam-1', health);
    expect(g.clients[0].calls).toEqual(['health 0']);
    g.tiles.get('cam-1')!.detach();
    // Health for a camera with no tile is not kept.
    g.pictures.setHealth('cam-1', health);
    g.clock.advance(1_000);
    g.attach('cam-1');
    // The same health again reaches the new view: nothing of the old tile's was left behind.
    g.pictures.setHealth('cam-1', health);
    expect(g.clients[1].calls).toEqual(['health 0']);
    g.pictures.dispose();
    g.pictures.setHealth('cam-1', health);
    expect(g.clients[1].calls).toEqual(['health 0', 'close']);
    expect(g.pictures.readout()).toEqual({});
  });

  it('says a camera whose tile goes has lost its picture, and that its tile made again has one only after its own', () => {
    const g = grid();
    g.attach('cam-1');
    g.tiles.get('cam-1')!.detach();
    expect(g.lost).toEqual([]);
    g.clock.advance(1_000);
    g.attach('cam-1');
    g.clients[1].draw(30);
    expect(g.firsts).toEqual(['cam-1']);
    g.tiles.get('cam-1')!.detach();
    expect(g.lost).toEqual(['cam-1']);
    g.clock.advance(1_000);
    g.attach('cam-1');
    expect(g.pictures.readout()['cam-1']).toMatchObject({ started: true, pictured: false });
    g.clock.advance(1_000);
    expect(g.firsts).toEqual(['cam-1']);
    g.clients[2].draw(40);
    expect(g.firsts).toEqual(['cam-1', 'cam-1']);
  });

  it('hands on the last picture of each view that closes, if it drew one', () => {
    const g = grid();
    g.attach(...ids(3));
    g.client('cam-1').draw(100);
    g.client('cam-2').draw(100);
    g.tiles.get('cam-1')!.detach();
    g.pictures.dispose();
    expect(g.last).toEqual([['cam-1', 'cam-1’s last'], ['cam-2', 'cam-2’s last']]);
  });

  it('stops watching a removed tile and never opens one removed while it waited', () => {
    const g = grid({ watched: true, visible: false });
    g.pictures.setOrder(ids(2));
    g.attach(...ids(2));
    g.view(true, ...ids(2));
    g.tiles.get('cam-2')!.detach();
    g.pictures.setVisible(true);
    g.clock.advance(1_000);
    expect(g.opened()).toEqual(['cam-1']);
    expect(g.watched.has(g.tiles.get('cam-2')!.tile)).toBe(false);
  });

  it('tells a view all its canvas holds in one message: on opening, and each change once', () => {
    const g = grid();
    const at = (view: TilePlace['view'], width: number, height: number, whole = width): TilePlace => ({ view, size: { width, height, ratio: 1, css: { width, height } }, picture: { width: whole, height: 450 } });
    const half = { x: 0.25, y: 0, w: 0.5, h: 1 };
    g.pictures.setPlace('cam-1', at(half, 400, 450, 800));
    g.attach('cam-1', 'cam-2');
    g.clock.advance(60);
    // Known before the view opens, so its first stream is already the right one.
    expect(g.client('cam-1').start).toEqual(at(half, 400, 450, 800));
    expect(g.client('cam-2').start).toBeUndefined();
    g.pictures.setPlace('cam-1', at({ ...half }, 400, 450, 800));
    expect(g.client('cam-1').calls).toEqual([]);
    g.pictures.setPlace('cam-1', at(half, 400, 450, 800), true);
    g.pictures.setPlace('cam-1', at(null, 800, 450));
    g.pictures.setPlace('cam-2', at({ x: 0, y: 0.1, w: 1, h: 0.8 }, 800, 360));
    expect(g.client('cam-1').calls).toEqual(['place 0 0.25 0 0.5 1 on 400×450 of 800×450, framing', 'place 0 all on 800×450 of 800×450']);
    expect(g.client('cam-2').calls).toEqual(['place 0 0 0.1 1 0.8 on 800×360 of 800×450']);
    g.pictures.dispose();
  });

  it('passes new health to a started view, once per change', () => {
    const g = grid();
    g.attach('cam-1');
    const first = { main: {}, sub: {} } as unknown as StreamsHealth;
    const second = { main: {}, sub: {} } as unknown as StreamsHealth;
    g.pictures.setHealth('cam-1', first);
    g.pictures.setHealth('cam-1', first);
    g.pictures.setHealth('cam-1', second);
    g.pictures.setHealth('cam-1', undefined);
    expect(g.client('cam-1').calls).toEqual(['health 0', 'health 0', 'health 0']);
    expect(g.client('cam-1').health).toBeUndefined();
  });

  it('opens nothing while the tab is hidden, and goes on when it shows', () => {
    const g = grid({ visible: false });
    g.pictures.setOrder(ids(2));
    g.attach(...ids(2));
    g.clock.advance(1_000);
    expect(g.opened()).toEqual([]);
    g.pictures.setVisible(true);
    g.clock.advance(1_000);
    expect(g.opened()).toEqual(ids(2));
  });

  it('says once per tile that its first picture is drawn, as the view tells it, with no timer of its own', () => {
    const g = grid();
    g.pictures.setOrder(ids(2));
    g.attach(...ids(2));
    g.clock.advance(60);
    expect(g.clock.pending).toBe(0);
    expect(g.firsts).toEqual([]);
    g.client('cam-2').draw(400);
    expect(g.firsts).toEqual(['cam-2']);
    g.client('cam-2').draw(460);
    g.client('cam-1').draw(700);
    g.client('cam-1').draw(760);
    expect(g.firsts).toEqual(['cam-2', 'cam-1']);
    expect(g.clock.pending).toBe(0);
    expect(g.pictures.readout()['cam-1']).toMatchObject({ pictured: true, stats: { firstMs: 700 } });
  });

  it('runs no timer while one tile of sixteen never gets a picture (a camera off, offline or failing)', () => {
    const g = grid({ watched: true });
    g.pictures.setOrder(ids(16));
    g.attach(...ids(16));
    g.view(true, ...ids(16));
    expect(g.opened()).toEqual(ids(16));
    for (const id of ids(15)) g.client(id).draw(100);
    expect(g.firsts).toEqual(ids(15));
    expect(g.clock.pending).toBe(0);
    g.clock.advance(60_000);
    expect(g.clock.pending).toBe(0);
    expect(g.firsts).toEqual(ids(15));
    expect(g.pictures.readout()['cam-16']).toMatchObject({ started: true, pictured: false });
  });

  it('tells the first picture of a tile paused before it had one once it is drawn after resuming', () => {
    const g = grid({ watched: true });
    g.attach('cam-1');
    g.view(true, 'cam-1');
    g.view(false, 'cam-1');
    expect(g.client('cam-1').calls).toEqual(['pause 0']);
    g.pictures.setVisible(false);
    g.pictures.setVisible(true);
    g.view(true, 'cam-1');
    expect(g.firsts).toEqual([]);
    g.client('cam-1').draw(900);
    expect(g.firsts).toEqual(['cam-1']);
    expect(g.clock.pending).toBe(0);
  });

  it('hears nothing more from the view of a tile that has gone', () => {
    const g = grid();
    g.attach('cam-1');
    const old = g.client('cam-1');
    g.tiles.get('cam-1')!.detach();
    expect(old.listeners.size).toBe(0);
    old.draw(10);
    expect(g.firsts).toEqual([]);
  });

  it('starts the tiles after one whose view cannot open, and says so once without trying it again', () => {
    const g = grid({ watched: true, failing: ['cam-1'] });
    g.pictures.setOrder(ids(3));
    g.attach(...ids(3));
    g.view(true, ...ids(3));
    expect(g.failures).toEqual(['cam-1']);
    g.clock.advance(1_000);
    expect(g.opened()).toEqual(['cam-2', 'cam-3']);
    expect(ids(3).map((id) => g.pictures.readout()[id].startedAt)).toEqual([null, 0, 0]);
    // Scrolled out of view and back, or more time passing, never tries it again.
    g.view(false, 'cam-1');
    g.view(true, 'cam-1');
    g.clock.advance(10_000);
    expect(g.attempts).toEqual(ids(3));
    expect(g.failures).toEqual(['cam-1']);
    expect(g.clock.pending).toBe(0);
    expect(g.pictures.readout()['cam-1']).toMatchObject({ started: false, inView: true });
  });

  it('closes every view, stops watching and leaves no timer when disposed, and does nothing after', () => {
    const g = grid({ watched: true });
    g.pictures.setOrder(ids(3));
    g.attach(...ids(3));
    g.view(true, ...ids(3));
    g.pictures.dispose();
    expect(g.clients.map((client) => client.calls)).toEqual([['close'], ['close'], ['close']]);
    expect(g.disconnected()).toBe(true);
    expect(g.clock.pending).toBe(0);
    g.clock.advance(1_000);
    g.attach('cam-9');
    g.pictures.setVisible(false);
    g.pictures.setVisible(true);
    expect(g.opened()).toEqual(ids(3));
    expect(g.pictures.readout()).toEqual({});
  });
});

it('says nothing of the page’s message time while no view is open, and gives an open view’s', () => {
  const g = grid({ watched: true });
  g.attach('cam-1');
  expect(g.pictures.pageWorkMs).toBeNull();
  g.view(true, 'cam-1');
  expect(g.opened()).toEqual(['cam-1']);
  expect(g.pictures.pageWorkMs).toBe(0);
  g.tiles.get('cam-1')!.detach();
  expect(g.pictures.pageWorkMs).toBeNull();
});

describe('when each tile last drew', () => {
  it('is what its view last reported, and null for a tile with no view', () => {
    const g = grid({ watched: true });
    g.pictures.setOrder(ids(2));
    g.attach(...ids(2));
    g.view(true, 'cam-1');
    expect(g.opened()).toEqual(['cam-1']);
    expect(g.pictures.lastPictureAt('cam-1')).toBeNull();
    g.client('cam-1').stats = () => [{ firstMs: 5, lastDrawnAtMs: 1_234_000 } as LiveStats];
    expect(g.pictures.lastPictureAt('cam-1')).toBe(1_234_000);
    expect(g.pictures.lastPictureAt('cam-2')).toBeNull();
    expect(g.pictures.lastPictureAt('cam-9')).toBeNull();
  });
});
