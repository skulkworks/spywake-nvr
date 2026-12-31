import { describe, expect, it, vi } from 'vitest';
import { writable } from 'svelte/store';
import type { MirrorState } from '../src/lib/sw/mirror';
import { serverNowUs, serverOffsetUs } from '../src/ui/server-clock';
import { SessionStore } from '../src/ui/session';

describe('the server’s clock from /info', () => {
  it.each([
    ['the server 2 min ahead, an instant reply', 1_000_000_000 + 120_000_000_000, 1_000_000, 1_000_000, 120_000_000_000],
    ['the server 2 min behind', 1_000_000_000 - 120_000_000_000, 1_000_000, 1_000_000, -120_000_000_000],
    ['the same clocks, a 200 ms round trip: read at its middle', 1_000_000_100_000, 1_000_000_000, 1_000_000_200, 0],
    ['a slow reply moves the guess by half its time', 1_000_000_000_000, 1_000_000_000, 1_000_000_400, -200_000],
  ] as const)('%s', (_, serverNow, sent, received, offset) => {
    expect(serverOffsetUs(serverNow, sent, received)).toBe(offset);
  });

  it('gives the server’s time in whole microseconds', () => {
    expect(serverNowUs(1_000, 0)).toBe(1_000_000);
    expect(serverNowUs(1_000.0004, 5)).toBe(1_000_005);
    expect(serverNowUs(2_000, -120_000_000_000)).toBe(2_000_000 - 120_000_000_000);
  });
});

describe('the session’s server time', () => {
  const session = { kind: 'device', principal_id: 'device-1', user_id: 'user-1', role: 'viewer', grants: [] };
  const idleMirror = () => ({
    start() {}, stop() {},
    state: writable<MirrorState>({ cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' }),
  });

  /** A session whose device clock is `device.ms`, and a server whose clock reads `server.us` when /info is asked. */
  function setup() {
    const device = { ms: 1_000_000 };
    const server = { us: 0 };
    const paths: string[] = [];
    const send = vi.fn<typeof fetch>(async (input) => {
      const path = new URL(String(input)).pathname.replace(/^\/v0/, '');
      paths.push(path);
      if (path === '/session') return Response.json(session);
      if (path === '/info') {
        // The reply takes 100 ms; the server reads its clock halfway.
        device.ms += 50;
        const body = { id: 'i', versions: ['v0'], capabilities: [], timezone: 'Etc/UTC', now_us: server.us, build: 't', classes: [] };
        device.ms += 50;
        return Response.json(body);
      }
      return Response.json({ code: 'not_found', message: 'x' }, { status: 404 });
    });
    const store = new SessionStore({
      origin: 'https://127.0.0.1:8443', send, deviceName: () => 'test', mirror: idleMirror, now: () => device.ms,
      media: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
    });
    return { store, device, server, paths };
  }

  it('is the device’s own time before /info', () => {
    const { store } = setup();
    expect(store.serverNowUs()).toBe(1_000_000_000);
    store.dispose();
  });

  it('is the server’s time after sign-in, as the device’s clock moves on', async () => {
    const { store, device, server } = setup();
    // The device is 2 min behind: when it reads 1,000,050 ms the server reads 2 min more.
    server.us = (1_000_050 + 120_000) * 1_000;
    await store.start();
    expect(store.serverNowUs()).toBe((device.ms + 120_000) * 1_000);
    device.ms += 5_000;
    expect(store.serverNowUs()).toBe((device.ms + 120_000) * 1_000);
    store.dispose();
  });

  it('is read again from /info on a refresh', async () => {
    const { store, device, server, paths } = setup();
    server.us = (1_000_050 + 120_000) * 1_000;
    await store.start();
    // Now the device's clock is put 3 min ahead of the server's.
    device.ms += 10_000;
    server.us = (device.ms + 50 - 180_000) * 1_000;
    await store.refresh();
    expect(store.serverNowUs()).toBe((device.ms - 180_000) * 1_000);
    expect(paths).toEqual(['/session', '/info', '/session', '/info']);
    store.dispose();
  });
});
