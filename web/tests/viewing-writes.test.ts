import { describe, expect, it } from 'vitest';
import type { Item_for_Viewing, PutViewing, Viewing } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { ItemWriter, Lifetime, type EngineContext, type Item } from '../src/ui/settings/engine';
import { outcomeLine } from '../src/ui/settings/lines';
import {
  choiceOf, fieldChange, rereadRecovered, sayField, viewingAdapter, viewingBody, type Refusal, type ViewingClient,
} from '../src/ui/settings/viewing-writes';
import { WriteSession } from '../src/ui/settings/write-session';

// Settings → Viewing's writes through the settings engine, and the rules for the tile field and the page's lifetime,
// moved here from the temporary controls' own save.

const SEED: Viewing = { not_moving: 'faint', labels: 'class', tile_boxes: 'from_320', plain_motion: 'faint', plain_motion_tiles: 'off', not_moving_labels: 'off' };
const { plain_motion_tiles: _tiles, not_moving_labels: _still, ...BASE } = SEED;
/** The fields every item has. */
const BASE_FIELDS = ['labels', 'not_moving', 'plain_motion', 'tile_boxes'];
const item = (value: Partial<Viewing>, version = 2): Item<Viewing> => ({ version, value: { ...SEED, ...value } });
const answer = (value: Viewing, version: number): Result<Item_for_Viewing> => ({ ok: true, value: { id: 'installation', version, value }, headers: new Headers(), status: 200 });
const stale = (currentVersion: number): Result<Item_for_Viewing> => ({
  ok: false, kind: 'api', code: 'stale_version', error: { code: 'stale_version', message: 'Stale', current_version: currentVersion }, status: 412,
});
const CTX: EngineContext = { connected: () => true };

/** A client whose PUTs answer `puts` in turn and whose GETs answer `reads` in turn (the last one again after). */
function client(puts: Result<Item_for_Viewing>[], reads: Result<Item_for_Viewing>[] = []) {
  const sent: { body: PutViewing; match: string }[] = [];
  const counts = { reads: 0 };
  const c: ViewingClient = {
    putViewing: async (body, match) => { sent.push({ body, match }); return puts[Math.min(sent.length - 1, puts.length - 1)]; },
    viewing: async () => {
      counts.reads++;
      return reads[Math.min(counts.reads - 1, reads.length - 1)] ?? { ok: false, kind: 'network', message: 'down' };
    },
  };
  return { c, sent, counts };
}

/** A writer over `c` that knows `known`. */
function writer(c: ViewingClient, known: Item<Viewing> | null, options: { mirrored?: () => Item<Viewing> | null; context?: EngineContext } = {}) {
  const refusals: Refusal[] = [];
  const w = new ItemWriter(viewingAdapter(c, {
    mirrored: options.mirrored ?? (() => null),
    refused: (each) => refusals.push(each),
  }), options.context ?? CTX, known);
  return { w, refusals };
}

describe('the body of a Viewing write', () => {
  it('sends every field the PUT requires, and the optional fields the value has', () => {
    const whole: Viewing = { ...SEED, not_moving_labels: 'on', time_format: '12h' };
    expect(viewingBody(whole)).toEqual(whole);
    // Never made up for a value without it.
    expect(Object.keys(viewingBody(BASE)).sort()).toEqual(BASE_FIELDS);
  });

  it('reads a time format left out as 24-hour (CLOCK)', () => {
    const twelve: Viewing = { ...SEED, time_format: '12h' };
    expect(sayField('time_format', SEED)).toBe('24-hour');
    expect(sayField('time_format', twelve)).toBe('12-hour');
    expect(choiceOf('time_format', twelve)?.button).toBe('12-Hour');
  });

  it('after a failed read again, waits for a mirror item newer than the refused attempt', () => {
    expect(rereadRecovered({ sent: 6, current: null }, null)).toBe(false);
    expect(rereadRecovered({ sent: 6, current: null }, item({}, 6))).toBe(false);
    expect(rereadRecovered({ sent: 6, current: null }, item({}, 7))).toBe(true);
  });

  it('and at least the server’s current version then: an item from between the two never ends it', () => {
    // A first 412 rebased the change onto version 7; its resend met a second 412 that said the server is at 9.
    expect(rereadRecovered({ sent: 7, current: 9 }, item({}, 7))).toBe(false);
    expect(rereadRecovered({ sent: 7, current: 9 }, item({}, 8))).toBe(false);
    expect(rereadRecovered({ sent: 7, current: 9 }, item({}, 9))).toBe(true);
    expect(rereadRecovered({ sent: 7, current: 9 }, item({}, 10))).toBe(true);
  });

  it('says each value as a row’s line says it, and gives each choice its button', () => {
    expect(sayField('labels', item({ labels: 'class_confidence' }).value)).toBe('class and confidence');
    expect(sayField('plain_motion', SEED)).toBe('faint mark');
    expect(sayField('plain_motion_tiles', BASE)).toBe('off');
    expect(sayField('not_moving_labels', BASE)).toBe('off');
    expect(choiceOf('tile_boxes', SEED)?.button).toBe('From 320 px');
  });
});

describe('saving a change to Viewing through the engine', () => {
  it('sends every field as the item has it with the one changed, and If-Match of its version', async () => {
    const next = { ...SEED, plain_motion: 'listed' as const, plain_motion_tiles: 'on' as const };
    const { c, sent } = client([answer(next, 5)]);
    const { w } = writer(c, item({ plain_motion: 'listed' }, 4));
    expect(await w.save(w.begin(), fieldChange('plain_motion_tiles', 'on'))).toEqual({ kind: 'saved', item: { version: 5, value: next } });
    expect(sent).toEqual([{ body: next, match: '"4"' }]);
  });

  it('changes a box rule and keeps every other field as the item has it', async () => {
    const { c, sent } = client([answer({ ...SEED, not_moving: 'hidden' }, 3)]);
    const { w } = writer(c, item({}, 2));
    expect((await w.save(w.begin(), fieldChange('not_moving', 'hidden'))).kind).toBe('saved');
    expect(sent[0].body).toEqual({ ...SEED, not_moving: 'hidden' });
  });

  it('on a 412 where only another field changed, sends the change once more on the current item, and saves it (4.2)', async () => {
    // Another admin changed the labels; this device changes things that aren't moving.
    const theirs = { ...SEED, labels: 'class_confidence' as const };
    const saved = { ...theirs, not_moving: 'hidden' as const };
    const { c, sent, counts } = client([stale(7), answer(saved, 8)], [answer(theirs, 7)]);
    const { w } = writer(c, item({}, 6));
    expect(await w.save(w.begin(), fieldChange('not_moving', 'hidden'))).toEqual({ kind: 'saved', item: { version: 8, value: saved } });
    expect(sent.map((each) => each.match)).toEqual(['"6"', '"7"']);
    expect(sent[1].body).toEqual(saved);
    expect(counts.reads).toBe(1);
  });

  it('on a 412 where the field itself changed, makes no change and says what it is now, with Change to', async () => {
    const theirs = { ...SEED, plain_motion: 'hidden' as const };
    const { c, sent } = client([stale(7)], [answer(theirs, 7)]);
    const { w } = writer(c, item({}, 6));
    const outcome = await w.save(w.begin(), fieldChange('plain_motion', 'listed'));
    expect(outcome).toEqual({ kind: 'conflict', current: { version: 7, value: theirs }, wanted: { ...SEED, plain_motion: 'listed' }, moved: ['plain_motion'] });
    expect(sent).toHaveLength(1);
    expect(outcomeLine(outcome, { say: (value) => sayField('plain_motion', value), shown: SEED })).toEqual({
      tone: 'slow',
      text: 'Changed on another device a moment ago, to hidden, so your change to listed wasn’t made.',
      action: { label: 'Change to Listed', kind: 'change-to' },
    });
    // The item the writer knows is the server's now.
    expect(w.item).toEqual({ version: 7, value: theirs });
  });

  it('on a 412 whose read fails, makes no change and knows the current item is unread', async () => {
    const { c, sent } = client([stale(7)]);
    const { w } = writer(c, item({}, 6));
    expect(await w.save(w.begin(), fieldChange('plain_motion', 'listed'))).toEqual({ kind: 'conflict', current: null, wanted: { ...SEED, plain_motion: 'listed' }, moved: [] });
    expect(sent).toHaveLength(1);
  });

  it('tells the page each 412: the version that attempt was sent with and the server’s current one', async () => {
    // Sent at 6, refused (the server at 7, which a read gives with another field changed); sent again at 7, refused
    // with the server at 9, and that read fails.
    const { c, sent } = client([stale(7), stale(9)], [answer({ ...SEED, labels: 'class_confidence' }, 7), { ok: false, kind: 'network', message: 'down' }]);
    const { w, refusals } = writer(c, item({}, 6));
    const outcome = await w.save(w.begin(), fieldChange('not_moving', 'shown'));
    expect(outcome).toMatchObject({ kind: 'conflict', current: null });
    expect(sent.map((each) => each.match)).toEqual(['"6"', '"7"']);
    expect(refusals).toEqual([{ sent: 6, current: 7 }, { sent: 7, current: 9 }]);
  });

  it('says the server didn’t accept a refused change, with Try Again', async () => {
    const refused: Result<Item_for_Viewing> = { ok: false, kind: 'api', code: 'invalid_value', error: { code: 'invalid_value', message: 'Not a choice.' }, status: 422 };
    const { w } = writer(client([refused]).c, item({}));
    const outcome = await w.save(w.begin(), fieldChange('labels', 'class_confidence'));
    expect(outcome).toMatchObject({ kind: 'refused', status: 422, code: 'invalid_value' });
    expect(outcomeLine(outcome, { say: (value) => sayField('labels', value), shown: SEED })).toEqual({
      tone: 'bad', text: 'The server didn’t accept this change, so this is still class.', action: { label: 'Try Again', kind: 'try-again' },
    });
  });

  it('sends a 403 to the Settings access check, and says nothing itself', async () => {
    const forbidden: Result<Item_for_Viewing> = { ok: false, kind: 'api', code: 'forbidden', error: { code: 'forbidden', message: 'Admins only.' }, status: 403 };
    let checks = 0;
    const { w } = writer(client([forbidden]).c, item({}), { context: { connected: () => true, forbidden: () => { checks++; } } });
    const outcome = await w.save(w.begin(), fieldChange('plain_motion', 'listed'));
    expect(outcome).toEqual({ kind: 'forbidden' });
    expect(checks).toBe(1);
    expect(outcomeLine(outcome, { say: (value) => sayField('plain_motion', value), shown: SEED })).toBeNull();
  });

  it('belongs to the page’s lifetime: a held PUT is aborted when the page is left, and no read follows its 412', async () => {
    const life = new Lifetime();
    const context: EngineContext = { connected: () => true, lifetime: () => life };
    let release!: () => void;
    let aborted = false;
    let reads = 0;
    let puts = 0;
    const c: ViewingClient = {
      putViewing: (_body, _match, signal) => {
        puts++;
        signal?.addEventListener('abort', () => { aborted = true; });
        return new Promise((done) => { release = () => done(stale(7)); });
      },
      viewing: async () => { reads++; return answer(SEED, 9); },
    };
    const { w } = writer(c, item({}, 6), { context });
    const saving = w.save(w.begin(), fieldChange('plain_motion', 'listed'));
    await Promise.resolve();
    await Promise.resolve();
    life.end();
    release();
    expect(await saving).toEqual({ kind: 'stopped' });
    expect(aborted).toBe(true);
    expect(reads).toBe(0);
    // Nothing is sent once the lifetime has ended.
    expect(await w.save(w.begin(), fieldChange('plain_motion', 'hidden'))).toEqual({ kind: 'stopped' });
    expect([puts, reads]).toEqual([1, 0]);
  });

  it('reads nothing after a 412 whose answer comes once the sign-in has lost access', async () => {
    let allowed = true;
    let reads = 0;
    const c: ViewingClient = {
      putViewing: async () => { allowed = false; return stale(7); },
      viewing: async () => { reads++; return stale(7); },
    };
    const { w } = writer(c, item({}, 6), { context: { connected: () => true, allowed: () => allowed } });
    expect(await w.save(w.begin(), fieldChange('plain_motion', 'listed'))).toEqual({ kind: 'stopped' });
    expect(reads).toBe(0);
  });

  it('is waited for on both pages that show the item, whichever made the change (CLOCK)', async () => {
    for (const page of [undefined, { href: '/settings/server', setting: 'Time format' }]) {
      const session = new WriteSession(() => {});
      let answered!: (result: Result<Item_for_Viewing>) => void;
      const c: ViewingClient = { ...client([]).c, putViewing: () => new Promise((done) => { answered = done; }) };
      const w = new ItemWriter(viewingAdapter(c, { mirrored: () => null, page }), { ...CTX, writeSession: () => session }, item({}));
      const saving = w.save(w.begin(), fieldChange('plain_motion', 'listed'));
      const waits = ['/settings/viewing', '/settings/server'].map((path) => session.pendingAt(path));
      expect(waits.every((wait) => wait !== null)).toBe(true);
      expect(session.pendingAt('/settings/storage')).toBeNull();
      answered(answer({ ...SEED, plain_motion: 'listed' }, 3));
      await saving;
      await Promise.all(waits);
      session.life.end();
    }
  });

  it('sends nothing while the server isn’t answering, and queues nothing (4.5)', async () => {
    const { c, sent } = client([answer(SEED, 3)]);
    const { w } = writer(c, item({}), { context: { connected: () => false } });
    expect(await w.save(w.begin(), fieldChange('plain_motion', 'listed'))).toEqual({ kind: 'offline' });
    expect(sent).toHaveLength(0);
  });
});
