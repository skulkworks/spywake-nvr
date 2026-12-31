// A camera thumbnail's words while the page can't vouch for its picture, rendered as the server renders it with a
// stand-in session in the state the session publishes.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import type { Health, StreamState } from '../src/lib/sw/api';
import type { Access, GrantsState } from '../src/ui/session';
import Harness from './harness/CameraStillHarness.svelte';

function stream(state: StreamState) {
  return { state, since_us: 0, reconnects: 0, current_video: [], probe: {} as Health['streams']['main']['probe'], warnings: [] };
}
const live = { capabilities: [], streams: { main: stream('live'), sub: stream('live') } } as Health;

function thumbnail(access: Access, grants: GrantsState) {
  vi.stubGlobal('document', { visibilityState: 'visible', addEventListener: () => {}, removeEventListener: () => {} });
  const body = render(Harness, { props: { cameraId: 'cam-1', access, grants, health: live } }).body;
  return {
    words: body.match(/data-still-empty[^>]*>([^<]*)</)?.[1] ?? null,
    picture: body.includes('<img'),
    state: body.match(/data-camera-still="(\w+)"/)?.[1] ?? null,
  };
}

describe('a thumbnail while access is not known', () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it('says access couldn’t be checked when a reset’s grants read failed, with no picture', () => {
    // A reset that threw the entries away, then a failed read of /session: the session publishes check-failed while
    // the reset's grants are still not ready.
    expect(thumbnail('check-failed', { reset: 1, ready: false })).toEqual({ words: 'Access couldn’t be checked.', picture: false, state: 'empty' });
  });
  it('says access is being checked from a reset until the grants are read again', () => {
    expect(thumbnail('current', { reset: 1, ready: false })).toEqual({ words: 'Checking access…', picture: false, state: 'empty' });
    expect(thumbnail('checking', { reset: 1, ready: false })).toEqual({ words: 'Checking access…', picture: false, state: 'empty' });
  });
  it('has no words while its first look is on its way once access is current', () => {
    expect(thumbnail('current', { reset: null, ready: true })).toEqual({ words: null, picture: false, state: 'empty' });
  });
});
