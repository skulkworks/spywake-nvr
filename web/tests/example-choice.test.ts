// Settings → Viewing's example from a camera's own picture: which stored snapshot it draws, with the boxes the
// server stored for that moment, and the illustration on every failure. Plain TypeScript against stand-in sources.
import { describe, expect, it } from 'vitest';
import type { CameraTracks, CameraTracksQuery, IncidentItem, IncidentPage, IncidentsQuery, SnapshotRef, TrackClass, CameraTrack } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import {
  boxesAt, candidatesOf, chooseExample, LOOK_BACK_US, MOST_BOXES, MOST_LOOKS, rankOf, snapshotPictures, sourceLabel, type ExampleImage,
  type ExampleSources,
} from '../src/ui/settings/example-choice';

const S = 1_000_000;
const F = 65_535;
const CLASSES: TrackClass[] = [
  { code: 0, name: 'unknown', parent: null }, { code: 1, name: 'person', parent: null }, { code: 2, name: 'vehicle', parent: null },
  { code: 3, name: 'animal', parent: null }, { code: 302, name: 'cat', parent: 3 },
];

/**
 * A track confirmed at its start with one sample at each time in `at`, the box in fractions, each sample with its
 * still bit (`still`: the times at which the track was still, or every time for `true`).
 */
function track(id: string, cls: number, at: number[], box = [0.1, 0.2, 0.3, 0.4], extra: Partial<CameraTrack> = {}, still: boolean | number[] = false): CameraTrack {
  const bit = (t: number): 0 | 1 => (still === true || (Array.isArray(still) && still.includes(t)) ? 1 : 0);
  return {
    id, camera_id: 'cam-a', class: cls, start_us: at[0], last_us: at[at.length - 1], end_us: null, confirmed_us: at[0],
    stationary_since_us: null, max_confidence: Math.round(0.9 * F),
    samples: at.map((t) => [t, Math.round(box[0] * F), Math.round(box[1] * F), Math.round(box[2] * F), Math.round(box[3] * F), Math.round(0.88 * F), bit(t)]),
    ...extra,
  };
}
/** A car parked over every sample: each one's still bit set. */
const parked = (id: string, at: number[]) => track(id, 2, at, [0.05, 0.4, 0.4, 0.3], {}, true);
const walking = (id: string, at: number[]) => track(id, 1, at, [0.6, 0.3, 0.1, 0.3]);

function incident(id: string, camera: string, snapshotAt: number | null, widths = [640, 320]): IncidentItem {
  return {
    id, camera_id: camera, kind: 'object', start_us: (snapshotAt ?? 0) - S, end_us: null, activity_start_us: 0, activity_end_us: 0,
    classes: [1], track_ids: [], zone_ids: [],
    snapshot: snapshotAt === null ? null : { id: `snap-${id}`, at_us: snapshotAt, widths },
  };
}

const ok = <T>(value: T): Result<T> => ({ ok: true, value, headers: new Headers(), status: 200 });
const refused = <T>(status: number): Result<T> => ({ ok: false, kind: 'api', code: 'not_found', error: { code: 'not_found', message: 'no' }, status });

/** A decoded picture that counts how often it was let go of: exactly once is right. */
type Picture = ExampleImage & { id: string; closes: number };
function bitmap(id: string): Picture {
  const picture = { id, width: 640, height: 360, closes: 0, close() { picture.closes += 1; } };
  return picture as unknown as Picture;
}

/** Sources answering from tables, recording what was asked. A picture may be a promise the test settles. */
function sources(options: {
  incidents?: IncidentItem[] | Result<IncidentPage>;
  tracks?: Record<string, CameraTrack[] | Result<CameraTracks>>;
  pictures?: Record<string, Picture | null | Promise<Picture | null>>;
}) {
  const asked: string[] = [];
  const queries: IncidentsQuery[] = [];
  const looks: { snapshot: string; query: CameraTracksQuery }[] = [];
  const answers = options.incidents ?? [];
  const source: ExampleSources = {
    async incidents(query) {
      asked.push('incidents');
      queries.push(query);
      return Array.isArray(answers) ? ok({ items: answers }) : answers;
    },
    async tracks(camera, query) {
      asked.push(`tracks ${camera}`);
      const atUs = query.end_us - 1;
      const key = Object.keys(options.tracks ?? {}).find((name) => name === `${camera}@${atUs}`);
      looks.push({ snapshot: key ?? '', query });
      const table = key ? options.tracks![key] : [];
      return Array.isArray(table) ? ok({ camera_id: camera, start_us: query.start_us, end_us: query.end_us, tracks: table }) : table;
    },
    picture(snapshot: SnapshotRef) {
      asked.push(`picture ${snapshot.id}`);
      const answer = options.pictures?.[snapshot.id];
      return Promise.resolve(answer === undefined ? bitmap(snapshot.id) : answer);
    },
  };
  return { source, asked, queries, looks };
}

const named = (id: string) => ({ 'cam-a': 'Driveway', 'cam-b': 'Porch' } as Record<string, string>)[id] ?? null;
/** A catalog that never loses a camera. */
const kept = () => () => {};
const input = { analysis: true, stillSamples: true, classes: CLASSES, named, gone: kept };
/** A catalog whose cameras the test removes, telling whoever watches them, as the page's catalog does. */
function removable() {
  const removed = new Set<string>();
  const watching = new Set<{ id: string; then: () => void }>();
  return {
    named: (id: string) => (removed.has(id) ? null : named(id)),
    gone: (id: string, then: () => void) => {
      if (removed.has(id)) {
        then();
        return () => {};
      }
      const watch = { id, then };
      watching.add(watch);
      return () => { watching.delete(watch); };
    },
    remove(id: string) {
      removed.add(id);
      for (const watch of [...watching]) if (watch.id === id) { watching.delete(watch); watch.then(); }
    },
    watched: () => watching.size,
  };
}
const signal = () => new AbortController().signal;

describe('the boxes stored for a picture’s moment', () => {
  it('draws a track confirmed by the moment: a moving one only from a sample at the moment itself, a still one from its last still sample within the look back', () => {
    const at = 100 * S;
    const boxes = boxesAt([
      // A parked car stored every 5 s: its still sample 5 s before the picture.
      parked('car', [80 * S, 90 * S, 95 * S]),
      // A person measured at the picture.
      walking('person', [99 * S, at, 101 * S]),
      // Confirmed only after the picture: not drawn, though it has a sample then.
      { ...walking('confirmed-later', [99 * S, at]), confirmed_us: at + 1 },
      // Moving, last measured 800 ms before the picture (an occlusion): not drawn.
      walking('occluded', [98 * S, at - 800_000]),
      // Shown but never confirmed, ended before the picture, started after it, or last seen too long before it.
      track('unconfirmed', 1, [at], undefined, { confirmed_us: null }),
      track('ended', 1, [90 * S, 95 * S], undefined, { end_us: 95 * S }, true),
      track('later', 1, [at + 1]),
      track('stale', 2, [at - LOOK_BACK_US - 1], undefined, {}, true),
    ], at, CLASSES, true);
    expect(boxes.map((b) => [b.identity, b.className, b.parent, b.still, b.measuredUs])).toEqual([
      ['car', 'vehicle', 2, true, 95 * S],
      ['person', 'person', 1, false, at],
    ]);
    expect(boxes[0]).toMatchObject({ status: 'measured', dashed: false, opacity: 1, number: 1, firstUs: 80 * S });
    expect([boxes[0].x, boxes[0].y, boxes[0].width, boxes[0].height].map((v) => v.toFixed(4))).toEqual(['0.0500', '0.4000', '0.4000', '0.3000']);
    expect(boxes[1].confidence).toBeCloseTo(0.88, 4);
  });

  it('is still by the bit stored with the sample at the moment, whatever the track’s stationary_since_us says now', () => {
    const at = 100 * S;
    const boxes = boxesAt([
      // Parked at the picture, then drove off: the row says it is moving now.
      track('drove-off', 2, [at, 120 * S], [0.1, 0.5, 0.3, 0.2], { stationary_since_us: null }, [at]),
      // Moving at the picture, parked later: the row says it has been still since before the picture.
      track('parked-later', 2, [at, 160 * S], [0.5, 0.5, 0.3, 0.2], { stationary_since_us: 90 * S }, [160 * S]),
    ], at, CLASSES, true);
    expect(boxes.map((b) => [b.identity, b.still])).toEqual([['drove-off', true], ['parked-later', false]]);
  });

  it('without the server’s still bits, draws every box as moving and only from a sample at the moment', () => {
    const at = 100 * S;
    const boxes = boxesAt([
      track('drove-off', 2, [at], undefined, { stationary_since_us: 50 * S }),
      parked('decimated', [90 * S, 95 * S]),
      walking('person', [at]),
    ], at, CLASSES, false);
    expect(boxes.map((b) => [b.identity, b.still])).toEqual([['drove-off', false], ['person', false]]);
  });

  it('names a species by its class and colours it by its parent, and numbers each class in order of appearance', () => {
    const at = 100 * S;
    const boxes = boxesAt([
      parked('car', [95 * S, at]),
      track('cat', 302, [at]),
      walking('second', [98 * S, at]),
      walking('first', [97 * S, at]),
    ], at, CLASSES, true);
    expect(boxes.map((b) => [b.identity, b.still, b.className, b.parent, b.number])).toEqual([
      ['car', true, 'vehicle', 2, 1],
      ['cat', false, 'cat', 3, 1],
      ['second', false, 'person', 1, 2],
      ['first', false, 'person', 1, 1],
    ]);
  });
});

describe('how suitable a picture is', () => {
  const car = { parent: 2, still: true };
  const movingCar = { parent: 2, still: false };
  const person = { parent: 1, still: false };
  const stillPerson = { parent: 1, still: true };
  const cat = { parent: 3, still: false };
  it('ranks a parked vehicle with something moving first, then a person, then any boxes; none or too many is not suitable', () => {
    expect(rankOf([car, person])).toBe(0);
    expect(rankOf([car, movingCar])).toBe(0);
    expect(rankOf([car, cat])).toBe(0);
    expect(rankOf([car, stillPerson])).toBe(1);
    expect(rankOf([person])).toBe(1);
    expect(rankOf([car])).toBe(2);
    expect(rankOf([cat, movingCar])).toBe(2);
    expect(rankOf([])).toBeNull();
    expect(rankOf(Array.from({ length: MOST_BOXES }, () => person))).toBe(1);
    expect(rankOf([car, ...Array.from({ length: MOST_BOXES }, () => person)])).toBeNull();
  });

  it('lists each snapshot once, newest first, from cameras with a name, leaving out incidents without one', () => {
    const items = [
      incident('a', 'cam-a', 10 * S), incident('b', 'cam-b', 30 * S), incident('none', 'cam-a', null),
      incident('gone', 'cam-z', 40 * S), incident('c', 'cam-a', 20 * S), { ...incident('b2', 'cam-b', 30 * S), snapshot: incident('b', 'cam-b', 30 * S).snapshot },
    ];
    expect(candidatesOf(items, named).map((c) => `${c.cameraId} ${c.snapshot.id}`)).toEqual(['cam-b snap-b', 'cam-a snap-c', 'cam-a snap-a']);
  });
});

describe('choosing the picture', () => {
  const t = (n: number) => n * 60 * S;
  it('asks for the newest object incidents, then picks the newest of the best rank among the snapshots it looks at', async () => {
    const { source, queries, asked } = sources({
      incidents: [incident('1', 'cam-a', t(5)), incident('2', 'cam-a', t(4)), incident('3', 'cam-b', t(3)), incident('4', 'cam-b', t(2))],
      tracks: {
        [`cam-a@${t(5)}`]: [track('any', 3, [t(5)])],
        [`cam-a@${t(4)}`]: [walking('p1', [t(4)])],
        [`cam-b@${t(3)}`]: [walking('p2', [t(3)])],
        [`cam-b@${t(2)}`]: [parked('car', [t(2)]), walking('p3', [t(2)])],
      },
    });
    const chosen = await chooseExample(source, input, signal());
    expect(queries).toEqual([{ kinds: 'object', order: 'desc', limit: 40 }]);
    expect(chosen).toMatchObject({ cameraId: 'cam-b', snapshotId: 'snap-4', atUs: t(2), rank: 0 });
    expect(chosen!.boxes.map((b) => b.identity)).toEqual(['car', 'p3']);
    expect(asked.at(-1)).toBe('picture snap-4');
  });

  it('within a rank takes the newest, and stops looking at the first parked vehicle with something moving', async () => {
    const { source, asked } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-a', t(8)), incident('3', 'cam-a', t(7)), incident('4', 'cam-a', t(6))],
      tracks: {
        [`cam-a@${t(9)}`]: [walking('p1', [t(9)])],
        [`cam-a@${t(8)}`]: [walking('p2', [t(8)])],
        [`cam-a@${t(7)}`]: [parked('c1', [t(7)]), walking('p3', [t(7)])],
        [`cam-a@${t(6)}`]: [parked('c2', [t(6)]), walking('p4', [t(6)])],
      },
    });
    expect(await chooseExample(source, input, signal())).toMatchObject({ snapshotId: 'snap-3', rank: 0 });
    expect(asked.filter((a) => a.startsWith('tracks'))).toHaveLength(3);
  });

  it('with only persons, takes the newest person over newer pictures of anything else', async () => {
    const { source } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-b', t(8)), incident('3', 'cam-a', t(7))],
      tracks: {
        [`cam-a@${t(9)}`]: [track('cat', 302, [t(9)])],
        [`cam-b@${t(8)}`]: [walking('p1', [t(8)])],
        [`cam-a@${t(7)}`]: [walking('p2', [t(7)])],
      },
    });
    expect(await chooseExample(source, input, signal())).toMatchObject({ snapshotId: 'snap-2', cameraId: 'cam-b', rank: 1 });
  });

  it('takes any boxes when that is all there is, and leaves out a picture with too many boxes', async () => {
    const crowd = Array.from({ length: MOST_BOXES + 1 }, (_, i) => walking(`p${i}`, [t(9)]));
    const { source } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-a', t(8))],
      tracks: { [`cam-a@${t(9)}`]: crowd, [`cam-a@${t(8)}`]: [track('cat', 302, [t(8)])] },
    });
    expect(await chooseExample(source, input, signal())).toMatchObject({ snapshotId: 'snap-2', rank: 2 });
  });

  it('looks at no more than its bound of snapshots, each over the look back to just past its moment', async () => {
    const items = Array.from({ length: MOST_LOOKS + 3 }, (_, i) => incident(String(i), 'cam-a', t(100 - i)));
    const { source, looks } = sources({ incidents: items, tracks: { [`cam-a@${t(100 - MOST_LOOKS)}`]: [walking('late', [t(100 - MOST_LOOKS)])] } });
    expect(await chooseExample(source, input, signal())).toBeNull();
    expect(looks).toHaveLength(MOST_LOOKS);
    expect(looks[0].query).toEqual({ start_us: t(100) - LOOK_BACK_US, end_us: t(100) + 1, samples: true, still: true });
  });

  it('is nothing (the illustration) with nothing suitable: no incidents, no snapshots, no boxes', async () => {
    expect(await chooseExample(sources({ incidents: [] }).source, input, signal())).toBeNull();
    expect(await chooseExample(sources({ incidents: [incident('1', 'cam-a', null)] }).source, input, signal())).toBeNull();
    const empty = sources({ incidents: [incident('1', 'cam-a', t(1))], tracks: { [`cam-a@${t(1)}`]: [] } });
    expect(await chooseExample(empty.source, input, signal())).toBeNull();
    expect(empty.asked).toEqual(['incidents', 'tracks cam-a']);
  });
});

describe('the illustration on every failure', () => {
  const t = (n: number) => n * 60 * S;
  const good = { [`cam-a@${t(1)}`]: [walking('p', [t(1)])] };
  it('asks nothing on a server without analysis', async () => {
    const { source, asked } = sources({ incidents: [incident('1', 'cam-a', t(1))], tracks: good });
    expect(await chooseExample(source, { ...input, analysis: false }, signal())).toBeNull();
    expect(asked).toEqual([]);
  });

  it('when the incidents can’t be read: refused (no grant), not reachable, or an answer it can’t read', async () => {
    for (const answer of [refused<IncidentPage>(403), refused<IncidentPage>(404),
      { ok: false, kind: 'network', message: 'no' } as Result<IncidentPage>, { ok: false, kind: 'protocol', message: 'bad' } as Result<IncidentPage>]) {
      expect(await chooseExample(sources({ incidents: answer, tracks: good }).source, input, signal())).toBeNull();
    }
  });

  it('skips a snapshot whose boxes can’t be read, and is the illustration when none can', async () => {
    const { source } = sources({
      incidents: [incident('1', 'cam-a', t(2)), incident('2', 'cam-a', t(1))],
      tracks: { [`cam-a@${t(2)}`]: refused<CameraTracks>(404), ...good },
    });
    expect(await chooseExample(source, input, signal())).toMatchObject({ snapshotId: 'snap-2' });
    const none = sources({ incidents: [incident('1', 'cam-a', t(2))], tracks: { [`cam-a@${t(2)}`]: refused<CameraTracks>(503) } });
    expect(await chooseExample(none.source, input, signal())).toBeNull();
  });

  it('when the chosen picture can’t be read or won’t decode', async () => {
    const { source } = sources({ incidents: [incident('1', 'cam-a', t(1))], tracks: good, pictures: { 'snap-1': null } });
    expect(await chooseExample(source, input, signal())).toBeNull();
  });

  it('when the choice is stopped (the page left, or its time is up), letting go of a picture decoded after', async () => {
    const stop = new AbortController();
    const late = bitmap('snap-1');
    const { source } = sources({ incidents: [incident('1', 'cam-a', t(1))], tracks: good, pictures: { 'snap-1': late } });
    const picture = source.picture;
    source.picture = async (snapshot, s) => { stop.abort(); return picture(snapshot, s); };
    expect(await chooseExample(source, input, stop.signal)).toBeNull();
    // The choice settles at once; the picture is let go of when it arrives.
    await new Promise((done) => setTimeout(done));
    expect(late.closes).toBe(1);
    const early = sources({ incidents: [incident('1', 'cam-a', t(1))], tracks: good });
    const stopped = new AbortController();
    stopped.abort();
    expect(await chooseExample(early.source, input, stopped.signal)).toBeNull();
    expect(early.asked).toEqual([]);
  });
});

describe('when a picture can’t be had', () => {
  const t = (n: number) => n * 60 * S;
  /** A picture the test settles later, and whether anyone let go of what it gave. */
  function later() {
    let settle: (picture: Picture | null) => void = () => {};
    const promise = new Promise<Picture | null>((done) => { settle = done; });
    return { promise, settle: (picture: Picture | null) => settle(picture) };
  }

  it('an unreadable winner (404, or a picture that won’t decode) falls through to the next eligible one, in rank then time order', async () => {
    const { source, asked } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-a', t(8)), incident('3', 'cam-a', t(7)), incident('4', 'cam-a', t(6))],
      tracks: {
        [`cam-a@${t(9)}`]: [parked('c1', [t(9)]), walking('p1', [t(9)])],
        [`cam-a@${t(8)}`]: [walking('p2', [t(8)])],
        [`cam-a@${t(7)}`]: [parked('c2', [t(7)]), walking('p3', [t(7)])],
        [`cam-a@${t(6)}`]: [track('cat', 302, [t(6)])],
      },
      // The newest parked car with a walker answers 404; the next one is an invalid WebP. The newest person is next.
      pictures: { 'snap-1': null, 'snap-3': null },
    });
    expect(await chooseExample(source, input, signal())).toMatchObject({ snapshotId: 'snap-2', rank: 1 });
    // The second parked car is looked for (it would beat the person) before the person's picture is asked for.
    expect(asked.filter((a) => a.startsWith('picture'))).toEqual(['picture snap-1', 'picture snap-3', 'picture snap-2']);
    expect(asked.filter((a) => a.startsWith('tracks'))).toHaveLength(4);
  });

  it('is the illustration only once every eligible picture failed', async () => {
    const { source, asked } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-a', t(8))],
      tracks: { [`cam-a@${t(9)}`]: [walking('p1', [t(9)])], [`cam-a@${t(8)}`]: [walking('p2', [t(8)])] },
      pictures: { 'snap-1': null, 'snap-2': null },
    });
    expect(await chooseExample(source, input, signal())).toBeNull();
    expect(asked.filter((a) => a.startsWith('picture'))).toEqual(['picture snap-1', 'picture snap-2']);
  });

  it('settles at once when stopped while a decode never settles, and lets go of a picture that arrives after, once', async () => {
    const pending = later();
    const { source } = sources({ incidents: [incident('1', 'cam-a', t(1))], tracks: { [`cam-a@${t(1)}`]: [walking('p', [t(1)])] }, pictures: { 'snap-1': pending.promise } });
    const stop = new AbortController();
    const choice = chooseExample(source, input, stop.signal);
    await new Promise((done) => setTimeout(done, 5));
    stop.abort();
    expect(await choice).toBeNull();
    const late = bitmap('snap-1');
    pending.settle(late);
    await new Promise((done) => setTimeout(done, 0));
    expect(late.closes).toBe(1);
  });

  it('settles at once when stopped while a read never answers (the page left during a choice)', async () => {
    const { source } = sources({});
    source.incidents = () => new Promise(() => {});
    const stop = new AbortController();
    const choice = chooseExample(source, input, stop.signal);
    stop.abort();
    expect(await choice).toBeNull();
  });

  it('drops a picture whose camera left the catalog during the choice', async () => {
    let gone = false;
    const live = (id: string) => (gone && id === 'cam-a' ? null : named(id));
    const { source } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-b', t(8))],
      tracks: { [`cam-a@${t(9)}`]: [walking('p1', [t(9)])], [`cam-b@${t(8)}`]: [track('cat', 302, [t(8)])] },
    });
    const picture = source.picture;
    source.picture = (snapshot, s) => { gone = true; return picture(snapshot, s); };
    expect(await chooseExample(source, { ...input, named: live }, signal())).toMatchObject({ cameraId: 'cam-b', snapshotId: 'snap-2' });
  });

  it('a camera removed while its tracks are read gives up its place at once: the next camera’s picture is shown', async () => {
    const cameras = removable();
    const { source, asked } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-b', t(8))],
      tracks: { [`cam-b@${t(8)}`]: [walking('p2', [t(8)])] },
    });
    const tracks = source.tracks;
    let held: AbortSignal | null = null;
    source.tracks = (id, query, s) => {
      if (id !== 'cam-a') return tracks(id, query, s);
      asked.push(`tracks ${id}`);
      held = s;
      return new Promise(() => {});
    };
    const choice = chooseExample(source, { ...input, ...cameras }, signal());
    await expect.poll(() => held).not.toBeNull();
    cameras.remove('cam-a');
    const settled = await Promise.race([choice, new Promise((done) => setTimeout(() => done('still waiting on cam-a'), 200))]);
    expect(settled).toMatchObject({ cameraId: 'cam-b', snapshotId: 'snap-2' });
    // Its read was cancelled, and nothing is still watched.
    expect(held!.aborted).toBe(true);
    expect(cameras.watched()).toBe(0);
  });

  it('a camera removed while its picture is decoded gives up its place at once, and a picture decoded after is let go of once', async () => {
    const cameras = removable();
    const pending = later();
    const { source } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-b', t(8))],
      tracks: { [`cam-a@${t(9)}`]: [walking('p1', [t(9)])], [`cam-b@${t(8)}`]: [walking('p2', [t(8)])] },
      pictures: { 'snap-1': pending.promise },
    });
    const picture = source.picture;
    let decoding = false;
    source.picture = (snapshot, s) => { if (snapshot.id === 'snap-1') decoding = true; return picture(snapshot, s); };
    const choice = chooseExample(source, { ...input, ...cameras }, signal());
    await expect.poll(() => decoding).toBe(true);
    cameras.remove('cam-a');
    const settled = await Promise.race([choice, new Promise((done) => setTimeout(() => done('still waiting on cam-a'), 200))]);
    expect(settled).toMatchObject({ cameraId: 'cam-b', snapshotId: 'snap-2' });
    const late = bitmap('snap-1');
    pending.settle(late);
    await new Promise((done) => setTimeout(done, 0));
    expect(late.closes).toBe(1);
    expect(cameras.watched()).toBe(0);
  });

  it('against a server without still samples, asks without them and never ranks on stillness', async () => {
    const { source, looks } = sources({
      incidents: [incident('1', 'cam-a', t(9)), incident('2', 'cam-a', t(8))],
      tracks: {
        [`cam-a@${t(9)}`]: [parked('car', [t(9)]), track('cat', 302, [t(9)])],
        [`cam-a@${t(8)}`]: [walking('p', [t(8)])],
      },
    });
    expect(await chooseExample(source, { ...input, stillSamples: false }, signal())).toMatchObject({ snapshotId: 'snap-2', rank: 1 });
    expect(looks[0].query).toEqual({ start_us: t(9) - LOOK_BACK_US, end_us: t(9) + 1, samples: true });
  });
});

describe('a snapshot’s picture', () => {
  const snapshot: SnapshotRef = { id: 'snap/1', at_us: 1, widths: [320, 640, 1280] };
  it('asks for the stored width that covers the camera view at the screen’s density, with the session cookie, and decodes it', async () => {
    const urls: string[] = [];
    const inits: RequestInit[] = [];
    const send = async (url: string | URL | Request, init?: RequestInit) => { urls.push(String(url)); inits.push(init!); return new Response(new Blob(['webp'])); };
    const decoded = bitmap('decoded');
    const stop = new AbortController();
    const picture = snapshotPictures('https://127.0.0.1:9', 2, send as typeof fetch, async () => decoded);
    expect(await picture(snapshot, stop.signal)).toBe(decoded);
    expect(urls).toEqual(['https://127.0.0.1:9/v0/snapshots/snap%2F1?width=1280']);
    // Never from the browser's cache: the server checks access again on every read.
    expect(inits[0]).toMatchObject({ credentials: 'same-origin', mode: 'same-origin', redirect: 'error', cache: 'no-store', signal: stop.signal });
    await snapshotPictures('https://127.0.0.1:9', 1, send as typeof fetch, async () => decoded)(snapshot, stop.signal);
    expect(urls[1]).toBe('https://127.0.0.1:9/v0/snapshots/snap%2F1?width=640');
  });

  it('is null when it is refused, not reachable, or won’t decode', async () => {
    const decode = async () => bitmap('x');
    const signal = new AbortController().signal;
    expect(await snapshotPictures('https://o', 1, (async () => new Response('no', { status: 404 })) as typeof fetch, decode)(snapshot, signal)).toBeNull();
    expect(await snapshotPictures('https://o', 1, (async () => { throw new TypeError('offline'); }) as typeof fetch, decode)(snapshot, signal)).toBeNull();
    expect(await snapshotPictures('https://o', 1, (async () => new Response('junk')) as typeof fetch, async () => { throw new Error('not a picture'); })(snapshot, signal)).toBeNull();
  });
});

describe('the words on the example', () => {
  const zone = 'Europe/London';
  const now = Date.UTC(2026, 11, 17, 15, 0) * 1000;
  it('says which camera and when for a real picture, and Illustration for the art', () => {
    expect(sourceLabel({ cameraName: 'Driveway', atUs: Date.UTC(2026, 11, 17, 14, 5, 9) * 1000 }, now, zone)).toBe('From Driveway, today at 14:05');
    expect(sourceLabel({ cameraName: 'Porch', atUs: Date.UTC(2026, 11, 16, 23, 59) * 1000 }, now, zone)).toBe('From Porch, yesterday at 23:59');
    expect(sourceLabel({ cameraName: 'Porch', atUs: Date.UTC(2026, 11, 9, 8, 30) * 1000 }, now, zone)).toBe('From Porch, Wed 9 Dec at 08:30');
    expect(sourceLabel({ cameraName: 'Porch', atUs: Date.UTC(2026, 10, 30, 8, 30) * 1000 }, now, zone)).toBe('From Porch, Mon 30 Nov at 08:30');
    expect(sourceLabel(null, now, zone)).toBe('Illustration');
  });
});
