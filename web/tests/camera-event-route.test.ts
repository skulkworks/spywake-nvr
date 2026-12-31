import { describe, expect, it } from 'vitest';
import { addressWithEvent, cameraEventAddress, eventInRoute, eventTarget, linkedPick, markTarget, pickBounds, rowBoundsFor, rowPickInRoute, rowTarget } from '../src/ui/camera-event-route';
import { eventSaveTarget } from '../src/ui/camera-save';
import { parseRoute } from '../src/ui/router';

const ID = '0193b7a0-1d2e-7c3f-8a4b-5c6d7e8f9a0b';
const OTHER = '0193b7a0-1d2e-7c3f-8a4b-5c6d7e8f9a0c';

describe('the event in the camera screen’s address', () => {
  it.each([
    [`/camera/garage?ev=${ID}`, 'garage', ID],
    [`/camera/garage?ev=${ID}&panel=1`, 'garage', ID],
    ['/camera/garage', 'garage', null],
    [`/camera/garage?ev=${ID}`, 'porch', null],
    [`/events?ev=${ID}`, 'garage', null],
  ] as const)('%s for %s', (address, camera, expected) => {
    expect(eventInRoute(parseRoute(address), camera)).toBe(expected);
  });

  it.each([
    ['set, keeping the panel and the rest', '/camera/garage?panel=1&x=1', ID, `/camera/garage?ev=${ID}&panel=1&x=1`],
    ['changed', `/camera/garage?ev=${ID}&panel=1`, OTHER, `/camera/garage?ev=${OTHER}&panel=1`],
    ['taken out', `/camera/garage?ev=${ID}&panel=1`, null, '/camera/garage?panel=1'],
  ] as const)('written: %s', (_, address, ev, expected) => {
    const written = addressWithEvent(parseRoute(address), 'garage', ev);
    expect(written).not.toBeNull();
    expect(parseRoute(written!)).toEqual(parseRoute(expected));
  });

  it('writes nothing when nothing changes or the screen is another’s', () => {
    expect(addressWithEvent(parseRoute(`/camera/garage?ev=${ID}`), 'garage', ID)).toBeNull();
    expect(addressWithEvent(parseRoute('/camera/garage'), 'garage', null)).toBeNull();
    expect(addressWithEvent(parseRoute('/camera/porch'), 'garage', ID)).toBeNull();
    expect(addressWithEvent(parseRoute('/events'), 'garage', ID)).toBeNull();
  });
});

describe('an event opened from a row (pick=row)', () => {
  it('is read only with its event, and only for this camera', () => {
    expect(rowPickInRoute(parseRoute(`/camera/garage?ev=${ID}&pick=row&panel=1`), 'garage')).toBe(true);
    expect(rowPickInRoute(parseRoute(`/camera/garage?ev=${ID}&panel=1`), 'garage')).toBe(false);
    expect(rowPickInRoute(parseRoute('/camera/garage?pick=row'), 'garage')).toBe(false);
    expect(rowPickInRoute(parseRoute(`/camera/garage?ev=${ID}&pick=row`), 'porch')).toBe(false);
  });

  it.each([
    ['kept while the selection is that row', `/camera/garage?ev=${ID}&pick=row&panel=1`, ID, true, null],
    ['dropped when the same incident is picked as a clip', `/camera/garage?ev=${ID}&pick=row&panel=1`, ID, false, `/camera/garage?ev=${ID}&panel=1`],
    ['dropped when the selection moves to another event', `/camera/garage?ev=${ID}&pick=row&panel=1`, OTHER, false, `/camera/garage?ev=${OTHER}&panel=1`],
    ['dropped with the selection', `/camera/garage?ev=${ID}&pick=row&panel=1`, null, false, '/camera/garage?panel=1'],
    ['written for a row picked on the screen', `/camera/garage?ev=${ID}&panel=1`, OTHER, true, `/camera/garage?ev=${OTHER}&pick=row&panel=1`],
  ] as const)('in the address: %s', (_, address, ev, row, expected) => {
    const written = addressWithEvent(parseRoute(address), 'garage', ev, row);
    if (expected === null) expect(written).toBeNull();
    else expect(written).toBe(expected);
  });

  it('is a row pick, so Save event saves the whole row; a plain link a clip pick, which saves the clip', () => {
    // A grouped row of two clips, 0–20 s and 40–55 s, as the camera's list holds it; the link names the second.
    const s = 1_000_000;
    const t0 = 1_797_000_000 * s;
    const first = { id: OTHER, start_us: t0, end_us: t0 + 20 * s };
    const second = { id: ID, start_us: t0 + 40 * s, end_us: t0 + 55 * s };
    const rows = [{ members: [first, second], startUs: t0, endUs: t0 + 55 * s, active: false }];
    const target = eventTarget(second);
    const save = (address: string) => eventSaveTarget({
      selectedId: ID, pick: linkedPick(parseRoute(address), 'garage', target, rows), rows, events: [], playheadUs: null,
    })?.event;
    expect(linkedPick(parseRoute(`/camera/garage?ev=${ID}&pick=row`), 'garage', target, rows)).toEqual({ kind: 'row', id: ID, row: rows[0] });
    expect(save(`/camera/garage?ev=${ID}&pick=row&panel=1`)).toEqual({ startUs: t0, endUs: t0 + 55 * s });
    expect(save(`/camera/garage?ev=${ID}&panel=1`)).toEqual({ startUs: t0 + 40 * s, endUs: t0 + 55 * s });
    // The row not yet in the camera's list when the link opens: a row pick still, the row taken once the list has it.
    expect(linkedPick(parseRoute(`/camera/garage?ev=${ID}&pick=row`), 'garage', target, [])).toEqual({ kind: 'row', id: ID, row: null });
    expect(eventSaveTarget({ selectedId: ID, pick: { kind: 'row', id: ID, row: null }, rows, events: [], playheadUs: null })?.event).toEqual({ startUs: t0, endUs: t0 + 55 * s });
  });
});

describe('where a phone row opens', () => {
  it('is the camera view at the event with the panel up, as a row pick', () => {
    const address = cameraEventAddress('garage', ID, 'row');
    expect(address).toBe(`/camera/garage?ev=${ID}&pick=row&panel=1`);
    expect(parseRoute(address!)).toEqual({ screen: 'camera', id: 'garage', query: { ev: ID, pick: 'row', panel: true } });
    expect(cameraEventAddress('garage', ID)).toBe(`/camera/garage?ev=${ID}&panel=1`);
  });

  it('is nothing for an id the address cannot carry', () => {
    expect(cameraEventAddress('gar age', ID)).toBeNull();
    expect(cameraEventAddress('garage', '../x')).toBeNull();
  });
});

describe('an event to open', () => {
  it('runs from the first picture to its end, or stays open while active', () => {
    expect(eventTarget({ id: ID, start_us: 5, end_us: 9 })).toEqual({ id: ID, startUs: 5, endUs: 9, active: false });
    expect(eventTarget({ id: ID, start_us: 5, end_us: null })).toEqual({ id: ID, startUs: 5, endUs: null, active: true });
    expect(eventTarget({ id: ID, start_us: 5 })).toEqual({ id: ID, startUs: 5, endUs: null, active: true });
  });

  it('says that it is an object left behind or taken away, whether it has a region or a list holds it or not', () => {
    for (const kind of ['left_object', 'object_removed'] as const) {
      expect(eventTarget({ id: ID, start_us: 5, end_us: 9, kind }).leftObject, kind).toBe(true);
      expect(rowTarget({ id: ID, start_us: 5, kind }, { startUs: 5, endUs: null, active: true }).leftObject, kind).toBe(true);
    }
    expect(markTarget({ id: ID, startUs: 5, endUs: 9, classes: ['left_object'] }).leftObject).toBe(true);
    expect(eventTarget({ id: ID, start_us: 5, kind: 'object' })).not.toHaveProperty('leftObject');
    expect(markTarget({ id: ID, startUs: 5, endUs: 9, classes: ['person'] })).not.toHaveProperty('leftObject');
  });

  it('from a grouped row: at the incident’s first picture, to the row’s end (open while the row is active)', () => {
    expect(rowTarget({ id: ID, start_us: 5, end_us: 9 }, { startUs: 5, endUs: 40, active: false })).toEqual({ id: ID, startUs: 5, endUs: 40, active: false, rowStartUs: 5 });
    expect(rowTarget({ id: ID, start_us: 5, end_us: 9 }, { startUs: 1, endUs: null, active: true })).toEqual({ id: ID, startUs: 5, endUs: null, active: true, rowStartUs: 1 });
    expect(rowTarget({ id: ID, start_us: 5, end_us: 9 }, null)).toEqual({ id: ID, startUs: 5, endUs: 9, active: false });
  });
});

describe('the row an open event belongs to', () => {
  const rows = [
    { members: [{ id: OTHER }], startUs: 100, endUs: 120, active: false },
    { members: [{ id: 'a' }, { id: ID }], startUs: 10, endUs: 132, active: false },
  ];

  it('comes from the embedding browser when it names the same incident, else from the camera\'s own list', () => {
    expect(rowBoundsFor(ID, { id: ID, startUs: 19, endUs: 132, active: false, rowStartUs: 10 }, rows)).toEqual({ startUs: 10, endUs: 132, active: false });
    expect(rowBoundsFor(ID, { id: OTHER, startUs: 100, endUs: 120, active: false }, rows)).toEqual({ startUs: 10, endUs: 132, active: false });
    expect(rowBoundsFor(ID, null, rows)).toEqual({ startUs: 10, endUs: 132, active: false });
    expect(rowBoundsFor(ID, { id: ID, startUs: 19, endUs: 25 }, [])).toEqual({ startUs: 19, endUs: 25, active: false });
  });

  it('is null with nothing selected or nothing known', () => {
    expect(rowBoundsFor(null, null, rows)).toBeNull();
    expect(rowBoundsFor('b', null, rows)).toBeNull();
  });
});

describe('the bounds a pick fits', () => {
  const rows = [{ members: [{ id: 'a' }, { id: ID }], startUs: 10, endUs: 132, active: false }];

  it('a row\'s own bounds when the pick came from a row', () => {
    expect(pickBounds({ id: ID, startUs: 19, endUs: 140, active: false, rowStartUs: 10 }, rows)).toEqual({ startUs: 10, endUs: 140, active: false });
  });

  it('a mark: the row the list holds it in, known at the moment of the pick', () => {
    expect(pickBounds({ id: ID, startUs: 19, endUs: 25 }, rows)).toEqual({ startUs: 10, endUs: 132, active: false });
  });

  it('the incident alone when no row holds it yet', () => {
    expect(pickBounds({ id: ID, startUs: 19, endUs: 25 }, [])).toEqual({ startUs: 19, endUs: 25, active: false });
    expect(pickBounds({ id: ID, startUs: 19, endUs: null, active: true }, [])).toEqual({ startUs: 19, endUs: null, active: true });
  });
});
