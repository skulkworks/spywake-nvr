import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get, writable } from 'svelte/store';
import type { Item_for_Viewing, Viewing } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { Lifetime, type Item } from '../src/ui/settings/engine';
import { UNREAD } from '../src/ui/settings/viewing-writes';
import { ViewingRows } from '../src/ui/settings/viewing-rows';

// The rows of the Viewing item that Settings → Viewing and Settings → Server share (`viewing-rows.ts`): what they read,
// when they stop, and which answers count. The browser specs (settings.spec, clock.spec) run them on both pages.

type Answer = Result<Item_for_Viewing>;
const SEED: Viewing = {
  not_moving: 'faint', labels: 'class', tile_boxes: 'from_320', plain_motion: 'faint', plain_motion_tiles: 'off', not_moving_labels: 'off', time_format: '24h',
};
const item = (value: Partial<Viewing>, version: number): Item<Viewing> => ({ version, value: { ...SEED, ...value } });
const ok = (value: Partial<Viewing>, version: number): Answer => (
  { ok: true, value: { id: 'installation', version, value: { ...SEED, ...value } }, headers: new Headers(), status: 200 });
const failed = (status: number, currentVersion?: number): Answer => (
  { ok: false, kind: 'api', code: 'unknown', error: { code: 'unknown', message: 'No.', current_version: currentVersion ?? null }, status });
const dropped: Answer = { ok: false, kind: 'network', message: 'down' };

/** The rows over a server whose answers the test gives: each request waits in `gets` or `puts` until it is answered. */
function rowsOn(start: { mirror?: Item<Viewing> | null } = {}) {
  const mirrored = writable<Item<Viewing> | null>(start.mirror === undefined ? item({}, 1) : start.mirror);
  const readable = writable(true);
  const gets: ((answer: Answer) => void)[] = [];
  const signals: (AbortSignal | undefined)[] = [];
  const puts: { match: string; body: unknown; answer: (answer: Answer) => void }[] = [];
  let life = new Lifetime();
  let connected = true;
  let back: (() => void) | null = null;
  const forbidden = vi.fn();
  const rows = new ViewingRows({
    client: {
      viewing: (signal) => new Promise((answer) => { gets.push(answer); signals.push(signal); }),
      putViewing: (body, match) => new Promise((answer) => { puts.push({ body, match, answer }); }),
    },
    engine: { connected: () => connected, lifetime: () => life, forbidden, reconnected: (run) => { back = run; return () => { back = null; }; } },
    mirrored, readable, canWrite: () => connected && life.alive,
  });
  return {
    rows, mirrored, readable, gets, signals, puts, forbidden,
    now: () => {
      const { shown, lines, unread } = get(rows.view);
      return { value: shown?.value.time_format ?? null, line: lines.time_format?.line.text ?? null, button: lines.time_format?.line.action?.label ?? null, unread: !!unread.time_format };
    },
    disconnect() { connected = false; readable.set(false); },
    reconnect() { connected = true; readable.set(true); back?.(); rows.reconnected(); },
    /** Access checked and still current: a new lifetime, as the Settings screen makes, and the mirror's item published again. */
    checked() {
      const item = get(mirrored);
      readable.set(false);
      mirrored.set(null);
      life.end();
      life = new Lifetime();
      readable.set(true);
      mirrored.set(item && { ...item });
    },
  };
}
const settle = () => vi.advanceTimersByTimeAsync(0);
const after = (seconds: number) => vi.advanceTimersByTimeAsync(seconds * 1_000);

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { vi.useRealTimers(); });

describe('reading what the rows don’t know', () => {
  it('reads nothing when the item is known', async () => {
    const page = rowsOn();
    await after(60);
    expect(page.gets).toHaveLength(0);
    expect(page.now()).toEqual({ value: '24h', line: null, button: null, unread: false });
  });

  it('reads the item when the mirror doesn’t have it', async () => {
    const page = rowsOn({ mirror: null });
    expect(page.now().value).toBeNull();
    expect(page.gets).toHaveLength(1);
    page.gets[0](ok({ time_format: '12h' }, 3));
    await settle();
    expect(page.now().value).toBe('12h');
    await after(60);
    expect(page.gets).toHaveLength(1);
  });

  it('asks again after 2 s, then twice as long each time up to 30 s, until one answers', async () => {
    const page = rowsOn({ mirror: null });
    const at: number[] = [];
    const start = Date.now();
    for (let seen = 0, tick = 0; tick < 100; tick++) {
      for (; seen < page.gets.length; seen++) {
        at.push((Date.now() - start) / 1_000);
        page.gets[seen](at.length < 7 ? failed(503) : ok({}, 1));
      }
      await after(1);
    }
    expect(at).toEqual([0, 2, 6, 14, 30, 60, 90]);
    expect(page.now().value).toBe('24h');
  });

  it.each([[403, 1], [404, 0]])('doesn’t ask again after a %i, not even once access is checked and current; a reconnection asks once more', async (status, checks) => {
    const page = rowsOn({ mirror: null });
    page.gets[0](failed(status));
    await settle();
    expect(page.forbidden).toHaveBeenCalledTimes(checks);
    page.checked();
    await after(120);
    expect(page.gets).toHaveLength(1);
    page.disconnect();
    page.reconnect();
    expect(page.gets).toHaveLength(2);
    page.gets[1](failed(status));
    await after(120);
    expect(page.gets).toHaveLength(2);
  });

  it('reads nothing while it may not, and starts again when it may', async () => {
    const page = rowsOn({ mirror: null });
    page.gets[0](failed(503));
    page.disconnect();
    await after(60);
    expect(page.gets).toHaveLength(1);
    page.reconnect();
    expect(page.gets).toHaveLength(2);
  });
});

describe('a read that was replaced or stopped, answering late', () => {
  /** Two reads: the first stalled when the socket dropped, the second made on the reconnection. */
  function twoReads(start: Parameters<typeof rowsOn>[0]) {
    const page = rowsOn(start);
    page.disconnect();
    page.reconnect();
    expect(page.gets).toHaveLength(2);
    return page;
  }

  it('changes nothing with a 404 once the mirror brought what it was for', async () => {
    const page = rowsOn({ mirror: null });
    expect(page.gets).toHaveLength(1);
    page.mirrored.set(item({ time_format: '12h' }, 2));
    page.gets[0](failed(404));
    await settle();
    expect(page.now()).toEqual({ value: '12h', line: null, button: null, unread: false });
    void page.rows.change('time_format', '24h');
    await settle();
    expect(page.puts.map((put) => put.match)).toEqual(['"2"']);
  });

  it('checks no access with a 403, and leaves the newer read its retries', async () => {
    const page = twoReads({ mirror: null });
    page.gets[0](failed(403));
    await settle();
    expect(page.forbidden).not.toHaveBeenCalled();
    page.gets[1](failed(503));
    await after(2);
    expect(page.gets).toHaveLength(3);
  });

  it('brings back no item after the newer read found none', async () => {
    const page = twoReads({ mirror: null });
    page.gets[1](failed(404));
    await settle();
    page.gets[0](ok({}, 1));
    await settle();
    expect(page.now().value).toBeNull();
  });

  it('is aborted, by the page going too', async () => {
    const page = twoReads({ mirror: null });
    expect(page.signals.map((signal) => signal?.aborted)).toEqual([true, false]);
    page.rows.end();
    expect(page.signals[1]?.aborted).toBe(true);
  });
});

describe('a change refused because the item changed elsewhere', () => {
  /** 12-hour chosen at version 1, refused at `current`, and the read after it failed with `status`. */
  async function refused(page: ReturnType<typeof rowsOn>, current: number, status = 503) {
    const at = page.puts.length;
    const reads = page.gets.length;
    void page.rows.change('time_format', '12h', at > 0);
    await settle();
    page.puts[at].answer(failed(412, current));
    await settle();
    page.gets[reads](failed(status));
    await settle();
  }

  it('leaves the row unread, offers nothing, and sends nothing until a read answers', async () => {
    const page = rowsOn();
    await refused(page, 2);
    expect(page.now()).toEqual({ value: '24h', line: UNREAD, button: null, unread: true });
    await page.rows.change('time_format', '12h');
    page.rows.act('time_format', 'change-to');
    await after(2);
    expect(page.puts).toHaveLength(1);
    page.gets[1](ok({ labels: 'class_confidence' }, 2));
    await settle();
    expect(page.now()).toMatchObject({ button: 'Change to 12-Hour', unread: false });
    page.rows.act('time_format', 'change-to');
    await settle();
    expect(page.puts[1].match).toBe('"2"');
    page.puts[1].answer(ok({ labels: 'class_confidence', time_format: '12h' }, 3));
    await settle();
    expect(page.now()).toEqual({ value: '12h', line: null, button: null, unread: false });
    await after(120);
    expect(page.gets).toHaveLength(2);
  });

  it('ignores a read asked before a newer refusal, however late it answers', async () => {
    const page = rowsOn();
    await refused(page, 2);
    await after(2);
    expect(page.gets).toHaveLength(2);
    // That read takes its time; the mirror brings version 2 meanwhile, and the change is refused again, at 3.
    page.mirrored.set(item({ labels: 'class_confidence' }, 2));
    expect(page.now()).toMatchObject({ button: 'Change to 12-Hour', unread: false });
    await refused(page, 3);
    expect(page.now().unread).toBe(true);
    page.gets[1](ok({ labels: 'class_confidence' }, 2));
    await settle();
    expect(page.now()).toEqual({ value: '24h', line: UNREAD, button: null, unread: true });
    // The row still reads for itself, once, and that answer counts.
    await after(2);
    expect(page.gets).toHaveLength(4);
    page.gets[3](ok({ time_format: '12h' }, 3));
    await settle();
    expect(page.now()).toEqual({ value: '12h', line: null, button: null, unread: false });
  });

  it('a read refused with 403 after it checks access once and isn’t repeated; a newer item ends it', async () => {
    const page = rowsOn();
    await refused(page, 2, 403);
    expect(page.forbidden).toHaveBeenCalledTimes(1);
    expect(page.now().unread).toBe(true);
    await after(120);
    expect(page.gets).toHaveLength(1);
    page.mirrored.set(item({}, 2));
    expect(page.now()).toMatchObject({ button: 'Change to 12-Hour', unread: false });
  });

  it('a 404 after it is a server without the setting, not a setting still to be read', async () => {
    const page = rowsOn();
    await refused(page, 2, 404);
    expect(page.now()).toEqual({ value: null, line: 'The server doesn’t have this setting now, so your change wasn’t made.', button: null, unread: false });
    await after(120);
    expect(page.gets.length).toBeLessThanOrEqual(2);
    expect(page.forbidden).not.toHaveBeenCalled();
  });

  it('draws nothing more once the page has gone, whatever still answers', async () => {
    const page = rowsOn();
    await refused(page, 2);
    await after(2);
    let drawn = 0;
    page.rows.view.subscribe(() => { drawn++; });
    page.rows.end();
    page.gets[1](ok({}, 2));
    page.mirrored.set(item({}, 5));
    await after(120);
    expect(drawn).toBe(1);
    expect(page.gets).toHaveLength(2);
  });

  it('says what the server has once a change without an answer can be read, on the reconnection', async () => {
    const page = rowsOn();
    void page.rows.change('time_format', '12h');
    await settle();
    page.puts[0].answer(dropped);
    await settle();
    page.gets[0](dropped);
    await settle();
    expect(page.now()).toEqual({ value: '24h', line: 'Couldn’t confirm the change.', button: null, unread: false });
    page.disconnect();
    page.reconnect();
    page.gets[1](ok({ time_format: '12h' }, 2));
    await settle();
    expect(page.now()).toEqual({ value: '12h', line: 'Couldn’t confirm the change. The server now has 12-hour.', button: null, unread: false });
    await after(60);
    expect(page.gets).toHaveLength(2);
  });

  it('takes a line’s button away when another device makes the same choice after it', async () => {
    const page = rowsOn();
    await refused(page, 2);
    page.mirrored.set(item({}, 2));
    expect(page.now().button).toBe('Change to 12-Hour');
    page.mirrored.set(item({ time_format: '12h' }, 3));
    expect(page.now()).toEqual({ value: '12h', line: null, button: null, unread: false });
  });
});
