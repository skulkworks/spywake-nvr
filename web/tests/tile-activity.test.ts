import { describe, expect, it } from 'vitest';
import type { IncidentItem } from '../src/lib/sw/api';
import { classParents } from '../src/ui/events/filter';
import { LiveIncidents } from '../src/ui/events/live';
import {
  ACTIVITY_COLOUR,
  activityByCamera,
  activitySpoken,
  liveActivity,
  activityWords,
  classNames,
  MOTION_LIT_US,
  RecentMotion,
  recentMotionFor,
  sameActivities,
  tileActivity,
  type TileActivity,
} from '../src/ui/tile-activity';
import {
  CAM1,
  CAM2,
  CAM3,
  FakeClock,
  incident,
  FakeFetch,
  FakeMirror,
  INFO,
  incidentEntry,
  nextId,
  openIncident,
} from './events-fakes';

const T0 = 1_800_000_000_000_000;
const parents = classParents(INFO.classes);
const names = classNames(INFO.classes);
const PERSON = 1, VEHICLE = 2, ANIMAL = 3, DEER = 305;

/** A LiveIncidents over a fake mirror, and the tiles' activity for the cameras shown, as the grid computes it. */
function setup(shown: readonly string[] = [CAM1, CAM2], options: { plainMotion?: boolean } = {}) {
  const fetch = new FakeFetch<string, IncidentItem>('IncidentItem');
  const live = new LiveIncidents({ info: INFO, fetchIncident: fetch.fetch, clock: new FakeClock(), random: () => 0 });
  const mirror = new FakeMirror();
  live.setMirror(mirror.state);
  const ids = new Set(shown);
  let last: ReadonlyMap<string, TileActivity> = new Map();
  let published = 0;
  // The grid keeps the map it has while every tile shows the same thing.
  const activity = () => {
    const next = liveActivity(live, ids, names, options);
    if (!sameActivities(next, last)) { last = next; published++; }
    return last;
  };
  return { live, mirror, activity, published: () => published };
}

describe('tile activity from live incidents', () => {
  it('lights a tile when an incident opens, in the class seen', () => {
    const { live, mirror, activity } = setup();
    expect(activity().size).toBe(0);
    const item = openIncident({ id: nextId(), camera_id: CAM1, classes: [PERSON], start_us: T0 });
    live.setMirror(mirror.upsert(incidentEntry(item)));
    expect(activity()).toEqual(new Map([[CAM1, { cls: 'person', label: 'Person' }]]));
  });

  it('follows an update that adds a second class, keeping the higher priority', () => {
    const { live, mirror, activity } = setup();
    const id = nextId();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id, camera_id: CAM1, classes: [ANIMAL], start_us: T0 }))));
    expect(activity().get(CAM1)).toEqual({ cls: 'animal', label: 'Animal' });
    // A vehicle joins the incident: it outranks an animal.
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id, camera_id: CAM1, classes: [ANIMAL, VEHICLE], start_us: T0 }), 2)));
    expect(activity().get(CAM1)).toEqual({ cls: 'vehicle', label: 'Vehicle' });
    // Then a person: it outranks both.
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id, camera_id: CAM1, classes: [ANIMAL, VEHICLE, PERSON], start_us: T0 }), 3)));
    expect(activity().get(CAM1)).toEqual({ cls: 'person', label: 'Person' });
  });

  it('takes the higher priority across two incidents on one camera, whichever opened first', () => {
    const { live, mirror, activity } = setup();
    const deer = openIncident({ id: nextId(), camera_id: CAM1, classes: [DEER], start_us: T0 });
    const car = openIncident({ id: nextId(), camera_id: CAM1, classes: [VEHICLE], start_us: T0 + 1_000_000 });
    live.setMirror(mirror.upsert(incidentEntry(deer)));
    expect(activity().get(CAM1)).toEqual({ cls: 'animal', label: 'Deer' });
    live.setMirror(mirror.upsert(incidentEntry(car)));
    expect(activity().get(CAM1)).toEqual({ cls: 'vehicle', label: 'Vehicle' });
    // The car's incident ends: the deer is still seen.
    live.setMirror(mirror.end({ ...car, end_us: T0 + 9_000_000 }, 2));
    expect(activity().get(CAM1)).toEqual({ cls: 'animal', label: 'Deer' });
  });

  it('goes out when the incident ends, while its final row is still being fetched', () => {
    const { live, mirror, activity } = setup();
    const item = openIncident({ id: nextId(), camera_id: CAM1, classes: [PERSON], start_us: T0 });
    live.setMirror(mirror.upsert(incidentEntry(item)));
    expect(activity().has(CAM1)).toBe(true);
    // Removed from the mirror with no final row in it: LiveIncidents asks for it, and the tile is out at once.
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: item.id }]));
    expect(live.closing.has(item.id)).toBe(true);
    expect(activity().size).toBe(0);
  });

  it('leaves out an incident for a camera not shown, without a new map for the grid', () => {
    const { live, mirror, activity, published } = setup([CAM1, CAM2]);
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM3, classes: [PERSON], start_us: T0 }))));
    expect(live.openFor(CAM3)).toHaveLength(1);
    expect(activity().size).toBe(0);
    expect(published()).toBe(0);
  });

  it('is rebuilt from the new snapshot after a reset of the mirror', () => {
    const { live, mirror, activity } = setup();
    const before = openIncident({ id: nextId(), camera_id: CAM1, classes: [PERSON], start_us: T0 });
    live.setMirror(mirror.upsert(incidentEntry(before)));
    expect([...activity().keys()]).toEqual([CAM1]);
    // Meanwhile the person left camera 1 and a car arrived on camera 2.
    const after = openIncident({ id: nextId(), camera_id: CAM2, classes: [VEHICLE], start_us: T0 + 5_000_000 });
    live.setMirror(mirror.reset([incidentEntry(after)]));
    expect(activity()).toEqual(new Map([[CAM2, { cls: 'vehicle', label: 'Vehicle' }]]));
  });

  it('goes out from a reset that discards the mirror until the new snapshot is applied, then shows what it holds', () => {
    const { live, mirror, activity } = setup();
    const person = openIncident({ id: nextId(), camera_id: CAM1, classes: [PERSON], start_us: T0 });
    live.setMirror(mirror.upsert(incidentEntry(person)));
    expect([...activity().keys()]).toEqual([CAM1]);
    // The generation changed (a permission change can do it): the mirror throws its entries away and waits for a snapshot.
    mirror.data.reset('generation_changed');
    live.setMirror(mirror.state);
    expect(activity().size).toBe(0);
    // The new snapshot: the person is still there, and a car on camera 2.
    const car = openIncident({ id: nextId(), camera_id: CAM2, classes: [VEHICLE], start_us: T0 + 1 });
    live.setMirror(mirror.snapshot([incidentEntry(person), incidentEntry(car)]));
    expect(activity()).toEqual(new Map([[CAM1, { cls: 'person', label: 'Person' }], [CAM2, { cls: 'vehicle', label: 'Vehicle' }]]));
  });

  it('takes the class from a replacement snapshot of a new generation that reuses an incident ID and version', () => {
    const { live, mirror, activity } = setup();
    const id = nextId();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id, camera_id: CAM1, classes: [ANIMAL], start_us: T0 }), 3)));
    expect(activity().get(CAM1)).toEqual({ cls: 'animal', label: 'Animal' });
    // The server restored its store: a new generation, whose snapshot has the same incident ID and version with
    // another class. The new generation's values drive the tile.
    mirror.data.reset('restored');
    live.setMirror(mirror.state);
    live.setMirror(mirror.snapshot([incidentEntry(openIncident({ id, camera_id: CAM1, classes: [VEHICLE], start_us: T0 }), 3)],
      '00000000-0000-4000-8000-0000000000aa'));
    expect(live.known).toBe(true);
    expect(activity().get(CAM1)).toEqual({ cls: 'vehicle', label: 'Vehicle' });
  });

  it('stays lit through a reset that keeps the mirror to resume from, and through a reconnect', () => {
    const { live, mirror, activity, published } = setup();
    const person = openIncident({ id: nextId(), camera_id: CAM1, classes: [PERSON], start_us: T0 });
    live.setMirror(mirror.upsert(incidentEntry(person)));
    expect([...activity().keys()]).toEqual([CAM1]);
    expect(published()).toBe(1);
    // A cursor that expired keeps the entries while the snapshot is taken again: no flicker.
    mirror.data.reset('cursor_expired');
    live.setMirror(mirror.state);
    expect([...activity().keys()]).toEqual([CAM1]);
    live.setMirror(mirror.snapshot([incidentEntry(person)]));
    expect([...activity().keys()]).toEqual([CAM1]);
    // A socket that drops and resumes from its cursor publishes states that keep the cursor.
    live.reconnected();
    live.setMirror({ ...mirror.state, phase: 'retrying' });
    expect([...activity().keys()]).toEqual([CAM1]);
    expect(published()).toBe(1);
  });

  it('never lights for plain motion', () => {
    const { live, mirror, activity } = setup();
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM1, kind: 'motion', classes: [], start_us: T0 }))));
    expect(live.openFor(CAM1)).toHaveLength(1);
    expect(activity().size).toBe(0);
  });
});

describe('plain motion on tiles, with Viewing’s switch on', () => {
  it('lights a tile for an open plain motion incident (should a server hold one open), quietly, and goes out when it ends', () => {
    const { live, mirror, activity } = setup([CAM1, CAM2], { plainMotion: true });
    const item = openIncident({ id: nextId(), camera_id: CAM1, kind: 'motion', classes: [], start_us: T0 });
    live.setMirror(mirror.upsert(incidentEntry(item)));
    expect(activity()).toEqual(new Map([[CAM1, { cls: 'motion', label: 'Motion' }]]));
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: item.id }]));
    expect(activity().size).toBe(0);
  });

  it('lets an object on the same camera win, whichever opened first, and lights the motion again when the object ends', () => {
    const { live, mirror, activity } = setup([CAM1, CAM2], { plainMotion: true });
    const motion = openIncident({ id: nextId(), camera_id: CAM1, kind: 'motion', classes: [], start_us: T0 });
    const person = openIncident({ id: nextId(), camera_id: CAM1, classes: [PERSON], start_us: T0 + 1_000_000 });
    const car = openIncident({ id: nextId(), camera_id: CAM2, classes: [VEHICLE], start_us: T0 });
    live.setMirror(mirror.upsert(incidentEntry(motion)));
    live.setMirror(mirror.upsert(incidentEntry(person)));
    live.setMirror(mirror.upsert(incidentEntry(car)));
    live.setMirror(mirror.upsert(incidentEntry(openIncident({ id: nextId(), camera_id: CAM2, kind: 'motion', classes: [], start_us: T0 - 1_000_000 }))));
    expect(activity()).toEqual(new Map([[CAM1, { cls: 'person', label: 'Person' }], [CAM2, { cls: 'vehicle', label: 'Vehicle' }]]));
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: person.id }]));
    expect(activity().get(CAM1)).toEqual({ cls: 'motion', label: 'Motion' });
  });

  it('is off by default, and never lights for a kind this client does not know', () => {
    expect(tileActivity([{ kind: 'motion', classes: [] }], parents, names)).toBeNull();
    expect(tileActivity([{ kind: 'motion', classes: [] }], parents, names, { plainMotion: false })).toBeNull();
    expect(tileActivity([{ kind: 'motion', classes: [] }], parents, names, { plainMotion: true })).toEqual({ cls: 'motion', label: 'Motion' });
    expect(tileActivity([{ kind: 'doorbell', classes: [] }], parents, names, { plainMotion: true })).toBeNull();
    expect(tileActivity([{ kind: 'motion', classes: [] }, { kind: 'object', classes: [DEER] }], parents, names, { plainMotion: true }))
      .toEqual({ cls: 'animal', label: 'Deer' });
  });

  it('is spoken as motion, not as an event of a class', () => {
    expect(activitySpoken({ cls: 'motion', label: 'Motion' })).toBe('Motion now');
  });
});

describe('plain motion that ended a moment ago, as the server publishes it', () => {
  const S = 1_000_000;
  /** A final motion row, as the server publishes plain motion: once, already ended. */
  const ended = (camera: string, activityEndUs: number) => incident({
    id: nextId(), camera_id: camera, kind: 'motion', classes: [], start_us: activityEndUs - 8 * S,
    activity_start_us: activityEndUs - 6 * S, activity_end_us: activityEndUs, end_us: activityEndUs + 2 * S,
  });

  /** A sign-in's events: its LiveIncidents, and what it owns, disposed at sign-out. */
  function signIn() {
    const fetch = new FakeFetch<string, IncidentItem>('IncidentItem');
    const live = new LiveIncidents({ info: INFO, fetchIncident: fetch.fetch, clock: new FakeClock(), random: () => 0 });
    const mirror = new FakeMirror();
    live.setMirror(mirror.state);
    const owned: { dispose(): void }[] = [];
    const events = { live, own: <T extends { dispose(): void }>(thing: T) => { owned.push(thing); return thing; } };
    const signOut = () => { for (const thing of owned) thing.dispose(); live.dispose(); };
    return { live, mirror, events, signOut };
  }

  /** The grid's wiring: the sign-in's RecentMotion, read with the open incidents, the switch deciding what is drawn. */
  function grid(plainMotion = true) {
    const { live, mirror, events, signOut } = signIn();
    let now = T0;
    const recent = recentMotionFor(events, () => now);
    const view = { plainMotion };
    const activity = () => {
      // As the grid's effect, run again on every change it reads: it asks for the sign-in's RecentMotion each time.
      const kept = recentMotionFor(events, () => now);
      if (view.plainMotion) kept.expire(now);
      return liveActivity(live, new Set([CAM1, CAM2]), names, { plainMotion: view.plainMotion, recentMotion: kept.current.values() });
    };
    return { live, mirror, events, recent, activity, view, signOut, at: (us: number) => { now = us; } };
  }

  it('lights its tile from its arrival until 15 s after the movement stopped', () => {
    const { live, mirror, recent, activity, at } = grid();
    const motion = ended(CAM1, T0 - 4 * S);
    // As the server publishes it: a version-1 terminal upsert and its removal in one event.
    live.setMirror(mirror.end(motion, 1));
    expect(activity()).toEqual(new Map([[CAM1, { cls: 'motion', label: 'Motion' }]]));
    expect(recent.nextExpiryUs()).toBe(motion.activity_end_us + MOTION_LIT_US);
    at(motion.activity_end_us + MOTION_LIT_US - 1);
    expect(activity().get(CAM1)).toEqual({ cls: 'motion', label: 'Motion' });
    at(motion.activity_end_us + MOTION_LIT_US);
    expect(activity().size).toBe(0);
    expect(recent.nextExpiryUs()).toBeNull();
  });

  it('keeps nothing for a row whose movement stopped 15 s ago or more, as an old row read again after a reconnect', () => {
    const { live, mirror, recent, activity } = grid();
    live.setMirror(mirror.end(ended(CAM1, T0 - MOTION_LIT_US), 1));
    expect(recent.current.size).toBe(0);
    expect(activity().size).toBe(0);
  });

  it('lets an object on the same camera win, and lights the motion again if the object ends first', () => {
    const { live, mirror, activity } = grid();
    const person = openIncident({ id: nextId(), camera_id: CAM1, classes: [PERSON], start_us: T0 - S });
    live.setMirror(mirror.upsert(incidentEntry(person)));
    live.setMirror(mirror.end(ended(CAM1, T0 - 2 * S), 1));
    live.setMirror(mirror.end(ended(CAM2, T0 - 2 * S), 1));
    expect(activity()).toEqual(new Map([[CAM1, { cls: 'person', label: 'Person' }], [CAM2, { cls: 'motion', label: 'Motion' }]]));
    live.setMirror(mirror.transaction([{ op: 'remove', kind: 'incident', id: person.id }]));
    expect(activity().get(CAM1)).toEqual({ cls: 'motion', label: 'Motion' });
  });

  it('keeps one RecentMotion for the sign-in, through redraws, a reset the mirror resumes from and a reconnect', () => {
    const { live, mirror, events, recent, activity, at } = grid();
    live.setMirror(mirror.end(ended(CAM1, T0 - 2 * S), 1));
    expect(activity().get(CAM1)).toEqual({ cls: 'motion', label: 'Motion' });
    expect(recentMotionFor(events, () => T0)).toBe(recent);
    // A cursor that expired keeps the entries while the snapshot is taken again; a socket resumes from its cursor.
    mirror.data.reset('cursor_expired');
    live.setMirror(mirror.state);
    live.setMirror(mirror.snapshot([]));
    live.reconnected();
    live.setMirror({ ...mirror.state, phase: 'retrying' });
    at(T0 + 12 * S);
    expect(activity().get(CAM1)).toEqual({ cls: 'motion', label: 'Motion' });
    // Its expiry still decides.
    at(T0 - 2 * S + MOTION_LIT_US);
    expect(activity().size).toBe(0);
  });

  it('keeps plain motion while the switch is off, so turning it on before the deadline lights the tile', () => {
    const { live, mirror, activity, view } = grid(false);
    live.setMirror(mirror.end(ended(CAM2, T0 - S), 1));
    expect(activity().size).toBe(0);
    view.plainMotion = true;
    expect(activity().get(CAM2)).toEqual({ cls: 'motion', label: 'Motion' });
  });

  it('lets it go on a reset that throws the mirror away, at sign-out, and starts empty for a new sign-in', () => {
    const first = grid();
    first.live.setMirror(first.mirror.end(ended(CAM1, T0 - S), 1));
    expect(first.recent.current.size).toBe(1);
    first.mirror.data.reset('generation_changed');
    first.live.setMirror(first.mirror.state);
    expect(first.recent.current.size).toBe(0);
    expect(first.activity().size).toBe(0);
    first.live.setMirror(first.mirror.snapshot([]));
    first.live.setMirror(first.mirror.end(ended(CAM1, T0 - S), 1));
    expect(first.recent.current.size).toBe(1);
    first.signOut();
    expect(first.recent.current.size).toBe(0);
    const second = grid();
    expect(second.recent).not.toBe(first.recent);
    expect(second.recent.current.size).toBe(0);
  });

  it('lights nothing with the switch off, and keeps only plain motion', () => {
    const off = grid(false);
    off.live.setMirror(off.mirror.end(ended(CAM1, T0 - 2 * S), 1));
    expect(off.activity().size).toBe(0);
    const recent = new RecentMotion();
    const object = incident({ id: nextId(), camera_id: CAM1, kind: 'object', classes: [PERSON], start_us: T0 - 9 * S, end_us: T0 - S });
    expect(recent.add([object], T0)).toBe(false);
    const motion = ended(CAM2, T0 - S);
    expect(recent.add([motion], T0)).toBe(true);
    const first = recent.current;
    expect(recent.add([motion], T0)).toBe(false);
    expect(recent.current).toBe(first);
    recent.clear();
    expect(recent.current.size).toBe(0);
  });
});

describe('the class a tile speaks for', () => {
  it.each([
    [[PERSON], 'person', 'Person'],
    [[VEHICLE], 'vehicle', 'Vehicle'],
    [[ANIMAL], 'animal', 'Animal'],
    [[DEER], 'animal', 'Deer'],
    [[DEER, VEHICLE], 'vehicle', 'Vehicle'],
    [[0], 'unknown', 'Unknown'],
    [[42], 'unknown', 'Unknown'],
    [[], 'unknown', 'Unknown'],
  ] as const)('classes %j show %s as %s', (classes, cls, label) => {
    expect(tileActivity([{ kind: 'object', classes: [...classes] }], parents, names)).toEqual({ cls, label });
  });

  it('names another class from /info.classes in the off-white of an unknown class', () => {
    const info = [...INFO.classes, { code: 7, name: 'package', parent: null }];
    expect(tileActivity([{ kind: 'object', classes: [7] }], classParents(info), classNames(info))).toEqual({ cls: 'unknown', label: 'Package' });
  });

  it('lights only for object incidents: never for plain motion or a kind this client does not know', () => {
    expect(tileActivity([{ kind: 'doorbell', classes: [] }], parents, names)).toBeNull();
    expect(tileActivity([{ kind: 'doorbell', classes: [PERSON] }], parents, names)).toBeNull();
    expect(tileActivity([{ kind: 'motion', classes: [] }], parents, names)).toBeNull();
    expect(tileActivity([{ kind: 'doorbell', classes: [PERSON] }, { kind: 'object', classes: [ANIMAL] }], parents, names))
      .toEqual({ cls: 'animal', label: 'Animal' });
  });

  it('gives nothing for no incidents', () => {
    expect(tileActivity([], parents, names)).toBeNull();
  });
});

describe('the outline colour', () => {
  it('is the class colour token for each class, and off-white for any other', () => {
    expect(ACTIVITY_COLOUR).toEqual({
      person: 'var(--sw-person)',
      vehicle: 'var(--sw-vehicle)',
      animal: 'var(--sw-animal)',
      unknown: 'var(--sw-box-unknown)',
      motion: 'var(--sw-tile-motion)',
    });
  });

  it('is never the accent token, which stays for selection and focus', () => {
    expect(Object.values(ACTIVITY_COLOUR)).not.toContain('var(--sw-accent)');
  });
});

describe('the chip', () => {
  const deer: TileActivity = { cls: 'animal', label: 'Deer' };

  it('has its word at 220 px and wider, and the dot alone below', () => {
    expect(activityWords(deer, 640)).toBe('Deer');
    expect(activityWords(deer, 220)).toBe('Deer');
    expect(activityWords(deer, 219.5)).toBeNull();
    expect(activityWords(deer, 160)).toBeNull();
  });

  it('is spoken in full at every width', () => {
    expect(activitySpoken(deer)).toBe('Deer event now');
  });
});
