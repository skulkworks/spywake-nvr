import { afterEach, describe, expect, it, vi } from 'vitest';
import { thumbnailsFor } from '../src/ui/event-thumbs';
import type { SessionEvents } from '../src/ui/session';

type HookWindow = { swDiagnostics?: boolean; swThumbs?: () => unknown };

/** A sign-in's events handle: `own`, and ending it disposes what it owns; `live` only for the cameras that left. */
function signIn() {
  const owned: { dispose(): void }[] = [];
  const live = { goneCameras: new Set<string>(), watch: () => () => {} };
  const events = { live, own: <T extends { dispose(): void }>(thing: T) => { owned.push(thing); return thing; } } as unknown as SessionEvents;
  return { events, end: () => { for (const thing of owned) thing.dispose(); } };
}

describe('the diagnostics thumbnail hook', () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it('goes with the sign-in that made it, and an older sign-in’s end never removes a newer one’s', () => {
    const page: HookWindow = { swDiagnostics: true };
    vi.stubGlobal('window', page);
    const first = signIn();
    thumbnailsFor(first.events, 'https://127.0.0.1');
    const firstHook = page.swThumbs;
    expect(firstHook).toBeTypeOf('function');
    const second = signIn();
    thumbnailsFor(second.events, 'https://127.0.0.1');
    const secondHook = page.swThumbs;
    expect(secondHook).not.toBe(firstHook);
    first.end();
    expect(page.swThumbs).toBe(secondHook);
    second.end();
    expect('swThumbs' in page).toBe(false);
  });
});
