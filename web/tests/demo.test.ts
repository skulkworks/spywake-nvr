// A visit to a demo server in the browser: how it is found out, begun, refused and ended, and what isn't shown for it.
import { get, writable } from 'svelte/store';
import { describe, expect, it, vi } from 'vitest';
import { aboutTime, DEMO, visitProblem } from '../src/ui/demo';
import { SessionStore } from '../src/ui/session';
import { sectionFor, visibleSections } from '../src/ui/settings/sections';
import type { MirrorState } from '../src/lib/sw/mirror';

const info = { id: 'demo', versions: ['v0'], capabilities: [], timezone: 'Etc/UTC', now_us: 1, build: 'test', classes: [], demo: true };
const session = { kind: 'device', principal_id: 'visit-1', user_id: 'nobody', role: 'viewer', grants: [] };
const nobody = () => Response.json({ code: 'unauthenticated', message: 'Sign in.', reason: 'demo' }, { status: 401 });
const refused = (reason: string, wait: number) => () =>
  Response.json({ code: 'rate_limited', message: 'Full.', reason }, { status: 429, headers: { 'Retry-After': String(wait) } });

function open(visits: () => Response) {
  let visiting = false;
  const asked: { path: string; body: unknown }[] = [];
  const store = new SessionStore({
    origin: 'https://127.0.0.1:8443', deviceName: () => 'Safari on Mac',
    media: new EventTarget(), network: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
    mirror: () => ({ start() {}, stop() {}, state: writable<MirrorState>({ cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' }) }),
    send: vi.fn<typeof fetch>(async (input, init) => {
      const path = new URL(String(input)).pathname;
      asked.push({ path, body: init?.body ? JSON.parse(String(init.body)) : null });
      if (path === '/v0/visits') {
        const reply = visits();
        visiting = reply.ok;
        return reply;
      }
      if (path === '/v0/logout') { visiting = false; return new Response(null, { status: 204 }); }
      if (!visiting) return nobody();
      return Response.json(path === '/v0/info' ? info : session);
    }),
  });
  return { store, asked, end: () => { visiting = false; } };
}

describe('a visit to a demo server', () => {
  it('is offered where the server says so, begins with one press, ends, begins again and is left', async () => {
    const { store, asked, end } = open(() => Response.json({ principal_id: 'visit-1' }, { status: 201 }));
    await store.start();
    expect(store.current.phase).toBe('signed-out');
    expect(get(store.demo)).toBe(true);
    expect(await store.startVisit()).toBe(true);
    expect(asked.find((each) => each.path === '/v0/visits')?.body).toEqual({ delivery: 'cookie' });
    expect(store.current).toMatchObject({ phase: 'signed-in', info: { demo: true } });
    end();
    await store.refresh();
    expect(store.current).toMatchObject({ phase: 'ended', info: { demo: true } });
    expect(await store.startVisit()).toBe(true);
    expect(await store.signOut()).toBe(true);
    expect(store.current.phase).toBe('signed-out');
    store.dispose();
  });

  it('offers a visit again to somebody who left after opening the page anew', async () => {
    const { store } = open(() => Response.json({}, { status: 201 }));
    await store.client.startVisit();
    await store.start();
    expect(store.current.phase).toBe('signed-in');
    await store.signOut();
    expect(get(store.demo)).toBe(true);
    store.dispose();
  });

  it('says that the demo is full, and leaves the sheet of an ended visit where it is', async () => {
    let full = false;
    const { store, end } = open(() => (full ? refused('demo_full', 120)() : Response.json({}, { status: 201 })));
    await store.start();
    await store.startVisit();
    full = true;
    end();
    await store.refresh();
    expect(await store.startVisit()).toBe(false);
    expect(get(store.visit)).toEqual({ busy: false, problem: 'The demo is full right now. Try again in about 2 minutes.' });
    expect(store.current.phase).toBe('ended');
    await store.signOut();
    expect(get(store.visit)).toEqual({ busy: false, problem: null });
    store.dispose();
  });

  it('has plain words for each reason', () => {
    const api = (reason: string, retryAfter: number) => visitProblem({ ok: false, kind: 'api', code: 'rate_limited', status: 429, retryAfter, error: { code: 'rate_limited', message: '', reason } });
    expect(api('demo_visits', 2400)).toBe('The demo has had many visits from your network. Try again in about 40 minutes.');
    expect(visitProblem({ ok: false, kind: 'network', message: '' })).toBe(DEMO.away);
    expect([20, 61, 3600].map(aboutTime)).toEqual(['about a minute', 'about 2 minutes', 'about an hour']);
  });

  it('shows nothing about an account in Settings', () => {
    const sections = visibleSections('viewer', [], true);
    expect(sections.map((each) => each.id)).toEqual(['device']);
    expect(sections[0].rows.some((row) => row.id === 'sign-out')).toBe(false);
    expect(sectionFor(['device'], 'viewer', [], true).kind).toBe('section');
    expect(sectionFor(['account'], 'viewer', [], true).kind).toBe('hidden');
  });
});
