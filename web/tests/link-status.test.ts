import { describe, expect, it } from 'vitest';
import { get, writable } from 'svelte/store';
import { linkStatus, offlineWords, staleTileState, tooManyWindowsWords, watchLink } from '../src/ui/link-status';
import type { Connection } from '../src/ui/session';

const UP: Connection = { down: false, retryAt: null, since: null, unreachable: false };
const down = (since: number, retryAt: number | null = null, unreachable = false): Connection => ({ down: true, retryAt, since, unreachable });

describe('the link to the server', () => {
  it('is connected while the event socket is up', () => {
    expect(linkStatus(UP)).toEqual({ kind: 'connected' });
  });

  it('a socket down is only reconnecting, however long; out of reach once the session found the server gone', () => {
    expect(linkStatus(down(10_000))).toEqual({ kind: 'reconnecting' });
    expect(linkStatus(down(10_000, 14_000))).toEqual({ kind: 'reconnecting' });
    expect(linkStatus(down(10_000, 14_000, true))).toEqual({ kind: 'offline' });
  });

  it('says when it tries again, counting down in whole seconds, and that it is trying while it does', () => {
    expect(offlineWords(14_000, 10_000)).toEqual({ headline: 'Can’t reach the server.', retry: 'Trying again in 4 s.' });
    expect(offlineWords(14_000, 10_001)).toEqual({ headline: 'Can’t reach the server.', retry: 'Trying again in 4 s.' });
    expect(offlineWords(14_000, 11_000)).toEqual({ headline: 'Can’t reach the server.', retry: 'Trying again in 3 s.' });
    expect(offlineWords(14_000, 14_000)).toEqual({ headline: 'Can’t reach the server.', retry: 'Trying again…' });
    expect(offlineWords(null, 14_000)).toEqual({ headline: 'Can’t reach the server.', retry: 'Trying again…' });
  });

  it('a tile out of reach says the age of the last picture it drew itself, counting up', () => {
    // Down at 10:00:10 UTC; this tile drew its last picture 5 s before that, another one 40 s before.
    const down = Date.UTC(2026, 11, 13, 10, 0, 10);
    const input = (lastPictureAt: number | null, now: number) => ({ linkDownAt: down, lastPictureAt, now, timeZone: 'UTC' });
    expect(staleTileState(input(down - 5_000, down + 7_000))).toEqual({
      tone: 'off', pulse: false, chip: null, detail: 'Last picture 12s ago', more: null,
      spoken: 'Can’t reach the server. Last picture 12s ago', changesAt: down + 8_000, awaitsPicture: false,
    });
    expect(staleTileState(input(down - 40_000, down + 7_000)).detail).toBe('Last picture 47s ago');
    expect(staleTileState(input(down - 5_000, down + 3_720_000)).detail).toBe('Last picture 1h 2m ago');
  });

  it('a tile that drew no picture says since when, from the moment the link went down, on the server’s clock', () => {
    const down = Date.UTC(2026, 11, 13, 10, 0, 10);
    expect(staleTileState({ linkDownAt: down, lastPictureAt: null, now: down + 7_000, timeZone: 'UTC' })).toMatchObject({
      tone: 'off', chip: null, detail: 'No picture since 10:00', spoken: 'Can’t reach the server. No picture since 10:00', awaitsPicture: false,
    });
    // The server's clock 2 minutes ahead of this device's.
    expect(staleTileState({ linkDownAt: down, lastPictureAt: null, now: down + 7_000, timeZone: 'UTC', offsetMs: 120_000 }).detail).toBe('No picture since 10:02');
  });

  it('watchLink follows the connection, with a new value only when the kind changes', () => {
    const connection = writable<Connection>(UP);
    const seen: string[] = [];
    const stop = watchLink(connection).subscribe((value) => seen.push(value.kind));
    connection.set(down(50_000, 51_000));
    connection.set(down(50_000, 53_000));
    expect(get(watchLink(connection)).kind).toBe('reconnecting');
    connection.set(down(50_000, 53_000, true));
    connection.set(UP);
    expect(seen).toEqual(['connected', 'reconnecting', 'offline', 'connected']);
    stop();
  });
});

describe('too many windows', () => {
  it('says the design’s words for the server’s limit, four when it does not say', () => {
    expect(tooManyWindowsWords(4)).toBe('Four windows are already streaming. Close one, or wait: this window takes over when a slot frees.');
    expect(tooManyWindowsWords(undefined)).toBe('Four windows are already streaming. Close one, or wait: this window takes over when a slot frees.');
    expect(tooManyWindowsWords(2)).toBe('Two windows are already streaming. Close one, or wait: this window takes over when a slot frees.');
    expect(tooManyWindowsWords(1)).toBe('One window is already streaming. Close one, or wait: this window takes over when a slot frees.');
    expect(tooManyWindowsWords(16)).toBe('16 windows are already streaming. Close one, or wait: this window takes over when a slot frees.');
  });
});
