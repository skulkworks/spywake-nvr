// The zones and masks editor's checks and writes: the outline checks match the
// server's (`sw_geom::Polygon::new`), the name and the 32 limit, and the writes against a fake server keeping zones
// and masks as the API does: create with If-None-Match, an edit with If-Match of the version the editor opened, a 412
// reviewed with both outlines, never sent again by itself.
import { describe, expect, it } from 'vitest';
import zoneFixture from '../../crates/sw-api/fixtures/zone.json';
import maskFixture from '../../crates/sw-api/fixtures/mask.json';
import type { ApiError, Item_for_Mask, Item_for_Zone, Point, PutMask, PutZone } from '../src/lib/sw/api';
import type { Precondition, Result } from '../src/lib/sw/control';
import { areaAdapter, areaOf, areaPut, AREA_FIELDS, areaField, createArea, LEFT_OBJECTS_CAPABILITY, sameArea, setAreaField, unclearSettled, type Area, type AreaClient } from '../src/ui/settings/area-writes';
import { FormDraft, ItemWriter, type EngineContext, type Progress } from '../src/ui/settings/engine';
import {
  area, cleaned, coordinate, crossingEdges, crossingMarks, insertAfter, midpoints, moveAll, movePoint, nameProblem, outlineProblem, point,
} from '../src/ui/settings/polygon';

const p = (x: number, y: number): Point => ({ x, y });
const square = [p(0.1, 0.1), p(0.5, 0.1), p(0.5, 0.5), p(0.1, 0.5)];

describe('outline checks, as the server makes them', () => {
  it('an open outline is not ready, and a closed square is', () => {
    expect(outlineProblem(square, false)).toBe('open');
    expect(outlineProblem(square, true)).toBeNull();
  });

  it('too few points, counted after repeats and a closing point are dropped', () => {
    expect(outlineProblem([p(0.1, 0.1), p(0.5, 0.1)], true)).toBe('too-few');
    expect(cleaned([p(0.1, 0.1), p(0.1, 0.1), p(0.5, 0.1), p(0.5, 0.5), p(0.1, 0.1)])).toEqual([p(0.1, 0.1), p(0.5, 0.1), p(0.5, 0.5)]);
    expect(outlineProblem([p(0.1, 0.1), p(0.5, 0.1), p(0.5, 0.1), p(0.1, 0.1)], true)).toBe('too-few');
  });

  it('more than 64 points', () => {
    const ring = Array.from({ length: 65 }, (_, i) => point(0.5 + 0.4 * Math.cos((i / 65) * 2 * Math.PI), 0.5 + 0.4 * Math.sin((i / 65) * 2 * Math.PI)));
    expect(outlineProblem(ring, true)).toBe('too-many');
    expect(outlineProblem(ring.slice(0, 64), true)).toBeNull();
  });

  it('crossing edges: a bow tie, and the edges that cross', () => {
    const bowTie = [p(0.1, 0.1), p(0.5, 0.5), p(0.5, 0.1), p(0.1, 0.5)];
    expect(outlineProblem(bowTie, true)).toBe('crossing');
    expect(crossingEdges(bowTie)).toEqual([0, 2]);
    expect(crossingEdges(square)).toEqual([]);
  });

  it('the marks come from the cleaned outline, mapped back to the drawn edges: a repeated point never marks a valid outline', () => {
    const [a, b, c, d] = square;
    // A, B, B, C, D: the server drops the second B. Drawn edge 1 (B to B) has no length, and nothing crosses.
    expect(outlineProblem([a, b, b, c, d], true)).toBeNull();
    expect(crossingMarks([a, b, b, c, d])).toEqual([]);
    // A closing point equal to the first: the same.
    expect(crossingMarks([a, b, c, d, a])).toEqual([]);
    // A bow tie with a repeat: the crossing edges are marked where they are drawn (A–C is drawn edge 0, B–D drawn edge 3).
    expect(crossingMarks([a, c, c, b, d])).toEqual([0, 3]);
    expect(crossingMarks([a, a, c, b, d])).toEqual([1, 3]);
    expect(crossingMarks([a, c, b, d])).toEqual(crossingEdges([a, c, b, d]));
  });

  it('touching counts as crossing, as on the server (a point on a non-neighbouring edge)', () => {
    const touching = [p(0.1, 0.1), p(0.5, 0.1), p(0.3, 0.1), p(0.3, 0.5)];
    expect(outlineProblem(touching, true)).toBe('crossing');
  });

  it('too small: the server’s 0.0001 of the picture', () => {
    const tiny = [p(0.1, 0.1), p(0.105, 0.1), p(0.105, 0.105), p(0.1, 0.105)];
    expect(area(tiny)).toBeLessThan(0.0001);
    expect(outlineProblem(tiny, true)).toBe('too-small');
    const enough = [p(0.1, 0.1), p(0.111, 0.1), p(0.111, 0.111), p(0.1, 0.111)];
    expect(outlineProblem(enough, true)).toBeNull();
  });

  it('the API fixtures’ outlines pass', () => {
    expect(outlineProblem(zoneFixture.value.polygon, true)).toBeNull();
    expect(outlineProblem(maskFixture.value.polygon, true)).toBeNull();
  });
});

describe('editing an outline keeps it inside the picture', () => {
  it('coordinates are clamped to [0, 1] and kept to five decimals', () => {
    expect(coordinate(-0.2)).toBe(0);
    expect(coordinate(1.7)).toBe(1);
    expect(coordinate(0.123456789)).toBe(0.12346);
    expect(movePoint(square, 1, p(1.3, -0.1))[1]).toEqual(p(1, 0));
  });

  it('moving the whole outline stops at the picture’s edge instead of changing it', () => {
    const moved = moveAll(square, 0.8, -0.5);
    expect(moved).toEqual([p(0.6, 0), p(1, 0), p(1, 0.4), p(0.6, 0.4)]);
  });

  it('a point added on an edge goes between that edge’s ends', () => {
    const middles = midpoints(square, true);
    expect(middles.map((m) => m.at)).toEqual([p(0.3, 0.1), p(0.5, 0.3), p(0.3, 0.5), p(0.1, 0.3)]);
    expect(insertAfter(square, 3, middles[3].at)).toEqual([...square, p(0.1, 0.3)]);
    // An open outline has no closing edge yet.
    expect(midpoints(square.slice(0, 3), false)).toHaveLength(2);
  });
});

describe('names', () => {
  it('trimmed, 1 to 64 characters, unique on the camera exactly as the server compares them', () => {
    expect(nameProblem('  ', [], 'zone')).toBe('Give the zone a name.');
    expect(nameProblem('x'.repeat(65), [], 'mask')).toBe('A name can be at most 64 characters.');
    expect(nameProblem(' ' + 'x'.repeat(64) + ' ', [], 'mask')).toBeNull();
    expect(nameProblem(' Driveway ', ['Driveway'], 'zone')).toBe('Another zone on this camera is called “Driveway”. Choose another name.');
    expect(nameProblem('driveway', ['Driveway'], 'zone')).toBeNull();
  });

  it('a name with an invisible or control character is refused, as the server refuses it (is_unprintable_display_char)', () => {
    const words = 'Names can’t contain invisible or control characters.';
    // The characters of the Rust function's own tests (valid_display_name and sanitize_display_name), and the zone test's.
    for (const bad of [
      'Back\nslider', 'Back\tslider', 'Back\x07slider', '\u200B', '\u202Egnirts', 'a\u2028b', '\uFEFF', '\u2066x', 'soft\u00ADhyphen',
      'mark\u061C', 'sep\u180Ex', 'para\u2029y', 'join\u2060z', 'evil\x1b[31mred', 'Gate\u200B', 'Line\nbreak', 'Drive\u200Bway',
      // Each end of the server's ranges, and C1 controls.
      '\u200F', '\u206F', '\u0085', '\u009F', '\x7F',
    ]) expect(nameProblem(bad, [], 'zone'), JSON.stringify(bad)).toBe(words);
    // Checked before trimming, as the server checks it: a trailing newline is refused, not trimmed away.
    expect(nameProblem('Gate\n', [], 'zone')).toBe(words);
    // Printable characters next to those ranges, and spaces the server trims, are fine.
    for (const good of ['Gate', '\u00A0Gate\u3000', 'Caf\u00E9', '\u2030 per mille', '\u2070', '\u2027']) expect(nameProblem(good, [], 'zone'), JSON.stringify(good)).toBeNull();
  });
});

const ZONE = '00000000-0000-4000-8000-000000000010';
const stale = (version: number): Result<never> => {
  const error: ApiError = { code: 'stale_version', message: 'stale version', current_version: version };
  return { ok: false, kind: 'api', code: 'stale_version', error, status: 412 };
};
const refused = (code: 'invalid_value'): Result<never> => ({ ok: false, kind: 'api', code, error: { code, message: 'invalid value' }, status: 422 });
const ok = <T>(value: T): Result<T> => ({ ok: true, value, headers: new Headers(), status: 200 });

/** Zones and masks on a fake server, with the requests it was sent. */
class Server implements AreaClient {
  zones = new Map<string, { version: number; value: PutZone }>();
  masks = new Map<string, { version: number; value: PutMask }>();
  readonly sent: { method: string; id: string; condition: Precondition; body: unknown }[] = [];
  /** Answers the next PUT with nothing (the connection drops) after it has been applied. */
  dropNext = false;
  refuseNext = false;
  /** Reads that fail (no answer) before one is answered again. */
  failReads = 0;

  zone = async (id: string): Promise<Result<Item_for_Zone>> => {
    if (this.failReads > 0) {
      this.failReads--;
      return { ok: false, kind: 'network', message: 'no answer' };
    }
    const item = this.zones.get(id);
    return item ? ok({ id, version: item.version, value: structuredClone(item.value) }) : { ok: false, kind: 'api', code: 'not_found', error: { code: 'not_found', message: 'not found' }, status: 404 };
  };
  mask = async (id: string): Promise<Result<Item_for_Mask>> => {
    const item = this.masks.get(id);
    return item ? ok({ id, version: item.version, value: structuredClone(item.value) }) : { ok: false, kind: 'api', code: 'not_found', error: { code: 'not_found', message: 'not found' }, status: 404 };
  };
  private apply<T>(store: Map<string, { version: number; value: T }>, id: string, body: T, condition: Precondition): Result<{ id: string; version: number; value: T }> {
    this.sent.push({ method: 'PUT', id, condition, body: structuredClone(body) });
    if (this.refuseNext) {
      this.refuseNext = false;
      return refused('invalid_value');
    }
    const now = store.get(id);
    if ('create' in condition ? now !== undefined : !now || condition.match !== `"${now.version}"`) return stale(now?.version ?? 0);
    // Stored as the server stores it: the outline with a point equal to the one before it dropped.
    const stored = structuredClone(body) as T & { polygon: Point[] };
    stored.polygon = stored.polygon.filter((q, i, all) => i === 0 || q.x !== all[i - 1].x || q.y !== all[i - 1].y);
    const next = { version: (now?.version ?? 0) + 1, value: stored as T };
    store.set(id, next);
    if (this.dropNext) {
      this.dropNext = false;
      return { ok: false, kind: 'network', message: 'dropped' };
    }
    return ok({ id, ...structuredClone(next) });
  }
  putZone = async (id: string, body: PutZone, condition: Precondition) => this.apply(this.zones, id, body, condition) as Result<Item_for_Zone>;
  putMask = async (id: string, body: PutMask, condition: Precondition) => this.apply(this.masks, id, body, condition) as Result<Item_for_Mask>;
}

const context: EngineContext = { connected: () => true };
const zoneValue = (): Area => areaOf('zone', zoneFixture.value as Area);

describe('a new zone or mask (Create)', () => {
  it('is sent with If-None-Match: * under its ID, its name trimmed, and comes back as stored', async () => {
    const server = new Server();
    const value: Area = { ...zoneValue(), name: '  Porch  ' };
    const outcome = await createArea(context, server, 'zone', ZONE, value);
    expect(outcome.kind).toBe('done');
    expect(server.sent).toEqual([{ method: 'PUT', id: ZONE, condition: { create: true }, body: { ...areaPut('zone', value), name: 'Porch' } }]);
    expect(server.zones.get(ZONE)?.value.name).toBe('Porch');
  });

  it('a zone the server sends without classes has none (any): an editor opened on it has nothing changed', () => {
    const { classes: _, ...bare } = zoneFixture.value;
    const value = areaOf('zone', bare as Area);
    expect(value.classes).toEqual([]);
    const draft = new FormDraft<Area>({ version: 1, value }, AREA_FIELDS.zone, areaField, setAreaField);
    for (const key of AREA_FIELDS.zone) draft.edit(key, areaField({ ...value, polygon: [...value.polygon], classes: [] }, key));
    expect(draft.dirty).toBe(false);
  });

  it('keeps left_objects when present and omits it when absent (an older server)', () => {
    expect(LEFT_OBJECTS_CAPABILITY).toBe('incidents.left_objects');
    expect(AREA_FIELDS.zone).toContain('left_objects');
    expect(AREA_FIELDS.mask).not.toContain('left_objects');

    const withLeft = areaOf('zone', { ...zoneFixture.value, left_objects: true } as Area);
    expect(withLeft.left_objects).toBe(true);
    expect(areaPut('zone', withLeft)).toMatchObject({ left_objects: true });

    const { left_objects: _, ...older } = zoneFixture.value;
    const withoutLeft = areaOf('zone', older as Area);
    expect(withoutLeft.left_objects).toBeUndefined();
    expect('left_objects' in areaPut('zone', withoutLeft)).toBe(false);
    expect('left_objects' in areaPut('mask', areaOf('mask', maskFixture.value as Area))).toBe(false);
    expect(sameArea('zone', withoutLeft, { ...withoutLeft, left_objects: false })).toBe(true);
    expect(sameArea('zone', withoutLeft, { ...withoutLeft, left_objects: true })).toBe(false);
  });

  it('tracks left_objects edits and reviews a conflict on it', async () => {
    const server = new Server();
    const initial = { ...areaPut('zone', zoneValue()), left_objects: false } as PutZone;
    server.zones.set(ZONE, { version: 1, value: initial });
    const writer = new ItemWriter(areaAdapter(server, 'zone', ZONE, () => null), context, { version: 1, value: areaOf('zone', initial as Area) });
    const draft = new FormDraft<Area>(writer.begin(), AREA_FIELDS.zone, areaField, setAreaField);

    draft.edit('left_objects', true);
    expect(draft.dirty).toBe(true);
    const saved = await writer.save(draft.baseline, draft.change());
    expect(saved).toMatchObject({ kind: 'saved', item: { version: 2, value: { left_objects: true } } });
    expect(server.sent[0].body).toMatchObject({ left_objects: true });

    // Conflict when another device flipped left_objects while editing.
    const nextDraft = new FormDraft<Area>(writer.begin(), AREA_FIELDS.zone, areaField, setAreaField);
    server.zones.set(ZONE, { version: 3, value: { ...server.zones.get(ZONE)!.value, left_objects: false } });
    nextDraft.edit('name', 'Front porch');
    const conflict = await writer.save(nextDraft.baseline, nextDraft.change());
    expect(conflict.kind).toBe('review');
    if (conflict.kind !== 'review') return;
    expect(nextDraft.review(conflict.current)).toEqual([{ key: 'left_objects', theirs: false, yours: true }]);
  });

  it('a mask carries what it applies to and no classes', () => {
    expect(areaPut('mask', areaOf('mask', maskFixture.value as Area))).toEqual({ ...maskFixture.value });
  });

  it('a lost answer reads what the server has under that ID; saving again with the same ID finds it there, never a second', async () => {
    const server = new Server();
    server.dropNext = true;
    const first = await createArea(context, server, 'zone', ZONE, zoneValue());
    expect(first).toMatchObject({ kind: 'unclear', observed: { version: 1 } });
    const again = await createArea(context, server, 'zone', ZONE, zoneValue());
    expect(again).toMatchObject({ kind: 'exists', value: { version: 1 } });
    expect(server.zones.size).toBe(1);
  });

  it('a 422 is a refusal with the server’s code', async () => {
    const server = new Server();
    server.refuseNext = true;
    expect(await createArea(context, server, 'zone', ZONE, zoneValue())).toMatchObject({ kind: 'refused', status: 422, code: 'invalid_value' });
  });
});

describe('an edit (Replace, a form)', () => {
  const opened = (server: Server) => {
    const stored = server.zones.get(ZONE)!;
    const known = { version: stored.version, value: areaOf('zone', stored.value as Area) };
    const writer = new ItemWriter(areaAdapter(server, 'zone', ZONE, () => null), context, known);
    const draft = new FormDraft<Area>(writer.begin(), AREA_FIELDS.zone, areaField, setAreaField);
    return { writer, draft };
  };
  const seed = (server: Server) => server.zones.set(ZONE, { version: 3, value: areaPut('zone', zoneValue()) as PutZone });

  it('sends the whole zone with If-Match of the version the editor opened', async () => {
    const server = new Server();
    seed(server);
    const { writer, draft } = opened(server);
    draft.edit('polygon', square);
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome).toMatchObject({ kind: 'saved', item: { version: 4 } });
    expect(server.sent[0].condition).toEqual({ match: '"3"' });
    expect(server.sent[0].body).toEqual({ ...areaPut('zone', zoneValue()), polygon: square });
  });

  it('a 412 is reviewed with both outlines, and nothing is sent again by itself', async () => {
    const server = new Server();
    seed(server);
    const { writer, draft } = opened(server);
    // Another device moves the outline while the editor is open.
    const theirs = [p(0.2, 0.2), p(0.8, 0.2), p(0.8, 0.8)];
    server.zones.set(ZONE, { version: 4, value: { ...server.zones.get(ZONE)!.value, polygon: theirs } });
    draft.edit('polygon', square);
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome.kind).toBe('review');
    expect(server.sent).toHaveLength(1);
    expect(server.zones.get(ZONE)!.value.polygon).toEqual(theirs);
    if (outcome.kind !== 'review') return;
    expect(draft.review(outcome.current)).toEqual([{ key: 'polygon', theirs, yours: square }]);

    // Keeping theirs: the draft is their zone, against their version.
    draft.resolve(outcome.current, { polygon: 'theirs' });
    expect(draft.draft.polygon).toEqual(theirs);
    expect(draft.baseline.version).toBe(4);
  });

  it('a change elsewhere to the name alone is still reviewed when this edit moved the outline (a form is never merged silently)', async () => {
    const server = new Server();
    seed(server);
    const { writer, draft } = opened(server);
    server.zones.set(ZONE, { version: 4, value: { ...server.zones.get(ZONE)!.value, name: 'Lane' } });
    draft.edit('polygon', square);
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome.kind).toBe('review');
    if (outcome.kind !== 'review') return;
    expect(draft.review(outcome.current)).toEqual([{ key: 'name', theirs: 'Lane', yours: 'Driveway' }]);
    // Their name and my outline: sent against their version.
    draft.resolve(outcome.current, { name: 'theirs' });
    const saved = await writer.save(writer.begin(), draft.change());
    expect(saved).toMatchObject({ kind: 'saved', item: { version: 5, value: { name: 'Lane', polygon: square } } });
    expect(server.sent.at(-1)!.condition).toEqual({ match: '"4"' });
  });

  it('an unclear save is settled by what the server has, compared as the server keeps it (cleaned), and a read after reconnect settles it later', async () => {
    const server = new Server();
    seed(server);
    let back = () => {};
    const reconnecting: EngineContext = { connected: () => true, reconnected: (run) => { back = run; return () => { back = () => {}; }; } };
    const stored = server.zones.get(ZONE)!;
    const writer = new ItemWriter(areaAdapter(server, 'zone', ZONE, () => null), reconnecting, { version: stored.version, value: areaOf('zone', stored.value as Area) });
    const draft = new FormDraft<Area>(writer.begin(), AREA_FIELDS.zone, areaField, setAreaField);
    // A square with a repeated point: the server keeps it without the repeat.
    const repeated = [square[0], square[1], square[1], square[2], square[3]];
    draft.edit('polygon', repeated);
    const sent = draft.draft;
    // The PUT goes through but its answer is lost, and the read that follows fails too.
    server.dropNext = true;
    server.failReads = 1;
    const steps: Progress<Area>[] = [];
    const outcome = await writer.save(draft.baseline, draft.change(), (step) => steps.push(step));
    expect(outcome).toEqual({ kind: 'unclear', observed: null });
    expect(unclearSettled('zone', outcome.kind === 'unclear' ? outcome.observed : null, sent)).toBe('unknown');
    expect(server.zones.get(ZONE)!.value.polygon).toEqual(square);
    // The event socket is back: the item is read again, and what the server has settles it as saved.
    back();
    await expect.poll(() => steps.find((step) => step.kind === 'read')).toBeTruthy();
    const read = steps.find((step) => step.kind === 'read')!;
    if (read.kind !== 'read') return;
    expect(read.observed).toMatchObject({ version: 4, value: { polygon: square } });
    expect(unclearSettled('zone', read.observed, sent)).toBe('saved');
    // A name trimmed by the server reads as saved too; another value, or none, doesn't.
    expect(unclearSettled('zone', read.observed, { ...sent, name: `  ${sent.name} ` })).toBe('saved');
    expect(unclearSettled('zone', read.observed, { ...sent, name: 'Other' })).toBe('different');
    expect(unclearSettled('zone', 'gone', sent)).toBe('gone');
  });

  it('a 422 from the server is a refusal, with nothing changed', async () => {
    const server = new Server();
    seed(server);
    const { writer, draft } = opened(server);
    draft.edit('name', 'Other');
    server.refuseNext = true;
    expect(await writer.save(draft.baseline, draft.change())).toMatchObject({ kind: 'refused', status: 422, code: 'invalid_value' });
    expect(server.zones.get(ZONE)!.version).toBe(3);
  });
});
