// The one camera order: the catalog in the server's order or by
// name, a drag moving a camera relative to its visible neighbours (within a group too), and the order written
// through the save engine with its hashed versions: a round trip, and a 412 after a reorder elsewhere.
import { describe, expect, it } from 'vitest';
import type { ApiError, Item_for_CameraOrder, PutCameraOrder } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { MirrorData } from '../src/lib/sw/mirror';
import { cameraLists } from '../src/ui/camera-list';
import { moveCamera, orderAdapter, orderChange, orderLine, OrderVersions, stepCamera, type OrderClient } from '../src/ui/camera-order';
import { catalogFrom, orderCatalog, type CatalogCamera } from '../src/ui/cameras';
import { ItemWriter, type EngineContext } from '../src/ui/settings/engine';
import { outcomeLine } from '../src/ui/settings/lines';
import { WriteSession } from '../src/ui/settings/write-session';

const camera = (id: string, name: string, state: CatalogCamera['state'] = 'active'): CatalogCamera => ({ id, name, enabled: state !== 'disabled', state });
const ids = (cameras: readonly CatalogCamera[]) => cameras.map((each) => each.id);

describe('the catalog’s order', () => {
  const cameras = [camera('a', 'Camera 10'), camera('b', 'Camera 2'), camera('c', 'Barn')];

  it('goes by name without the server’s order, as before camera.order', () => {
    expect(ids(orderCatalog(cameras, null))).toEqual(['c', 'b', 'a']);
  });

  it('follows the server’s order when there is one; a camera it doesn’t name goes after, by name', () => {
    expect(ids(orderCatalog(cameras, ['a', 'c', 'b']))).toEqual(['a', 'c', 'b']);
    expect(ids(orderCatalog([...cameras, camera('d', 'Attic')], ['b', 'a']))).toEqual(['b', 'a', 'd', 'c']);
  });

  it('reads the mirror’s camera_order item; an order naming a concealed camera leaves it out of nothing it shows', () => {
    const mirror = new MirrorData();
    mirror.replace({ generation: 'g', after: 1 }, [
      { id: 'a', version: 1, resource: { kind: 'catalog', data: { name: 'Camera 10', enabled: true, state: 'active' } } },
      { id: 'b', version: 1, resource: { kind: 'catalog', data: { name: 'Camera 2', enabled: true, state: 'hidden' } } },
      { id: 'inst', version: 77, resource: { kind: 'camera_order', data: { camera_ids: ['b', 'a'] } } },
    ]);
    expect(ids(catalogFrom(mirror.state))).toEqual(['b', 'a']);
  });
});

describe('dragging', () => {
  const order = ['a', 'b', 'c', 'd', 'e'];

  it('moves a camera to its new place in the list that shows them all', () => {
    expect(moveCamera(order, order, 'd', 0)).toEqual(['d', 'a', 'b', 'c', 'e']);
    expect(moveCamera(order, order, 'a', 4)).toEqual(['b', 'c', 'd', 'e', 'a']);
    expect(moveCamera(order, order, 'b', 2)).toEqual(['a', 'c', 'b', 'd', 'e']);
    expect(stepCamera(order, order, 'c', -1)).toEqual(['a', 'c', 'b', 'd', 'e']);
    expect(stepCamera(order, order, 'e', 1)).toEqual(order);
  });

  it('within a group moves the camera relative to its visible neighbours, and every other camera keeps its place', () => {
    // A list that shows only the Hidden cameras b, d and e.
    const hidden = ['b', 'd', 'e'];
    // e dragged first: just before b, where the others stay put.
    expect(moveCamera(order, hidden, 'e', 0)).toEqual(['a', 'e', 'b', 'c', 'd']);
    // b dragged after d: just after d.
    expect(moveCamera(order, hidden, 'b', 1)).toEqual(['a', 'c', 'd', 'b', 'e']);
    // The group's own order follows, and the Active cameras keep theirs.
    const cameras = order.map((id) => camera(id, id.toUpperCase(), hidden.includes(id) ? 'hidden' : 'active'));
    const moved = orderCatalog(cameras, moveCamera(order, hidden, 'e', 0));
    expect(cameraLists(moved, []).hidden).toEqual(['e', 'b', 'd']);
    expect(cameraLists(moved, []).grid).toEqual(['a', 'c']);
    // A device's saved arrangement still overrides the order for its grid.
    expect(cameraLists(moved, ['c', 'a']).grid).toEqual(['c', 'a']);
  });

  it('leaves the order as it is for a camera it doesn’t have', () => {
    expect(moveCamera(order, order, 'z', 0)).toEqual(order);
  });
});

/** The order on a fake server: a hashed version, PUT with If-Match, GET, and the API's 412 with `current_version`. */
class OrderServer implements OrderClient {
  ids = ['a', 'b', 'c'];
  readonly puts: { match: string; ids: readonly string[] }[] = [];
  hash = () => this.ids.reduce((sum, id, index) => sum * 31 + id.charCodeAt(0) * (index + 1), 7) % 1_000_003;
  private item = (): Item_for_CameraOrder => ({ id: 'inst', version: this.hash(), value: { camera_ids: [...this.ids] } });
  cameraOrder = async (): Promise<Result<Item_for_CameraOrder>> => ({ ok: true, value: this.item(), headers: new Headers(), status: 200 });
  putCameraOrder = async (body: PutCameraOrder, match: string): Promise<Result<Item_for_CameraOrder>> => {
    this.puts.push({ match, ids: body.camera_ids });
    if (match !== `"${this.hash()}"`) {
      const error: ApiError = { code: 'stale_version', message: 'The order changed.', current_version: this.hash() };
      return { ok: false, kind: 'api', code: 'stale_version', error, status: 412 };
    }
    this.ids = [...body.camera_ids];
    return { ok: true, value: this.item(), headers: new Headers(), status: 200 };
  };
}

const context: EngineContext = { connected: () => true };

describe('writing the order', () => {
  it('sends the whole list with the hash as If-Match, and takes the canonical list back (a round trip)', async () => {
    const server = new OrderServer();
    let mirror = { version: server.hash(), ids: [...server.ids] };
    const versions = new OrderVersions();
    const writer = new ItemWriter(orderAdapter(server, versions, () => mirror), context);
    writer.observe(versions.fromMirror(mirror.version, mirror.ids));
    const baseline = writer.begin();
    const next = moveCamera(server.ids, server.ids, 'c', 0);
    const outcome = await writer.save(baseline, orderChange(next));
    expect(outcome.kind).toBe('saved');
    expect(server.puts).toEqual([{ match: `"${mirror.version}"`, ids: ['c', 'a', 'b'] }]);
    expect(server.ids).toEqual(['c', 'a', 'b']);
    // The mirror delivers the same list: nothing moves back.
    mirror = { version: server.hash(), ids: [...server.ids] };
    writer.observe(versions.fromMirror(mirror.version, mirror.ids));
    expect(writer.shown?.value.camera_ids).toEqual(['c', 'a', 'b']);
    // A second drag goes against the new hash.
    const again = await writer.save(writer.begin(), orderChange(['a', 'c', 'b']));
    expect(again.kind).toBe('saved');
    expect(server.puts[1].match).toBe(`"${mirror.version}"`);
  });

  it('aborts a held confirming GET when the sign-in ends', async () => {
    const server = new OrderServer();
    const mirror = { version: server.hash(), ids: [...server.ids] };
    const versions = new OrderVersions();
    const session = new WriteSession(() => {});
    let started!: (signal?: AbortSignal) => void;
    const reading = new Promise<AbortSignal | undefined>((resolve) => { started = resolve; });
    const client: OrderClient = {
      putCameraOrder: async () => ({ ok: false, kind: 'network', message: 'dropped' }),
      cameraOrder: (signal) => {
        started(signal);
        return new Promise(() => {});
      },
    };
    const writer = new ItemWriter(orderAdapter(client, versions, () => mirror),
      { ...context, writeSession: () => session }, versions.fromMirror(mirror.version, mirror.ids));
    const saving = writer.save(writer.begin(), orderChange(['c', 'a', 'b']));
    const signal = await reading;
    session.life.end();
    expect(await saving).toEqual({ kind: 'stopped' });
    expect(signal?.aborted).toBe(true);
  });

  it('a reorder on another device first: 412, nothing overwritten, and the line says so with the current order', async () => {
    const server = new OrderServer();
    const mirror = { version: server.hash(), ids: [...server.ids] };
    const versions = new OrderVersions();
    const writer = new ItemWriter(orderAdapter(server, versions, () => mirror), context);
    writer.observe(versions.fromMirror(mirror.version, mirror.ids));
    const baseline = writer.begin();
    // Another admin moved b first; the mirror hasn't heard yet.
    server.ids = ['b', 'a', 'c'];
    const outcome = await writer.save(baseline, orderChange(['a', 'c', 'b']));
    expect(server.puts).toHaveLength(1);
    expect(server.ids).toEqual(['b', 'a', 'c']);
    expect(outcome.kind).toBe('conflict');
    if (outcome.kind !== 'conflict') return;
    expect(outcome.current?.value.camera_ids).toEqual(['b', 'a', 'c']);
    expect(writer.item?.value.camera_ids).toEqual(['b', 'a', 'c']);
    const line = outcomeLine(outcome, { say: (value) => value.camera_ids.join(', '), shown: outcome.current!.value });
    expect(line?.tone).toBe('slow');
  });

  it('an order changed elsewhere and changed back still matches: its hash names the same list', async () => {
    const server = new OrderServer();
    const versions = new OrderVersions();
    let mirror = { version: server.hash(), ids: [...server.ids] };
    const writer = new ItemWriter(orderAdapter(server, versions, () => mirror), context);
    writer.observe(versions.fromMirror(mirror.version, mirror.ids));
    // b first, then back: the mirror saw both, so the page's numbers keep rising.
    server.ids = ['b', 'a', 'c'];
    mirror = { version: server.hash(), ids: [...server.ids] };
    writer.observe(versions.fromMirror(mirror.version, mirror.ids));
    server.ids = ['a', 'b', 'c'];
    mirror = { version: server.hash(), ids: [...server.ids] };
    const back = versions.fromMirror(mirror.version, mirror.ids);
    writer.observe(back);
    expect(writer.item).toBe(back);
    const outcome = await writer.save(writer.begin(), orderChange(['c', 'b', 'a']));
    expect(outcome.kind).toBe('saved');
    expect(server.ids).toEqual(['c', 'b', 'a']);
  });
});

describe('the line a drag leaves', () => {
  it('says a reorder elsewhere won, a refusal, and an unclear outcome; nothing when saved or offline', () => {
    const item = { version: 1, value: { camera_ids: ['a'] } };
    expect(orderLine({ kind: 'conflict', current: item, wanted: item.value, moved: ['camera_ids'] }, 'Front porch')?.text)
      .toBe('The order was changed on another device a moment ago, so moving Front porch wasn’t done. This is the order now.');
    expect(orderLine({ kind: 'refused', status: 422, code: 'invalid_value', message: 'x' }, 'Barn')?.tone).toBe('bad');
    expect(orderLine({ kind: 'unclear', observed: item }, 'Barn')?.text).toBe('Couldn’t confirm the change. This is the server’s order now.');
    expect(orderLine({ kind: 'unclear', observed: null }, 'Barn')?.text).toBe('Couldn’t confirm the change.');
    expect(orderLine({ kind: 'saved', item }, 'Barn')).toBeNull();
    expect(orderLine({ kind: 'offline' }, 'Barn')).toBeNull();
  });
});
