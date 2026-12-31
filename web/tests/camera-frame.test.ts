import { describe, expect, it } from 'vitest';
import type { Health, StreamState } from '../src/lib/sw/api';
import { FRAME_TRUST_MS, LOOK_DEADLINE_MS, NO_FRAME_WORDS, frameStream, frameWanted, nextLook, noFrameWords, pausedWords, thumbnailAccess } from '../src/ui/settings/camera-frame';

function stream(state: StreamState) {
  return { state, since_us: 0, reconnects: 0, current_video: [], probe: {} as Health['streams']['main']['probe'], warnings: [] };
}
function health(sub: StreamState, main: StreamState = 'live'): Health {
  return { capabilities: [], streams: { main: stream(main), sub: stream(sub) } } as Health;
}

describe('whether the frame is asked for', () => {
  it('is while the frame’s stream is live', () => {
    expect(frameWanted(false, 'live')).toBe(true);
  });
  it('waits for the camera’s health (a camera just added has none yet)', () => {
    expect(frameWanted(false, null)).toBe(false);
  });
  it('is never for a Disabled camera, live or not', () => {
    expect(frameWanted(true, 'live')).toBe(false);
    expect(frameWanted(true, null)).toBe(false);
  });
  it('is not while the stream isn’t live: the server would have no frame', () => {
    for (const state of ['connecting', 'stalled', 'offline', 'refused', 'auth_failed', 'unsupported', 'disabled'] as const) {
      expect(frameWanted(false, state), state).toBe(false);
    }
  });
});

describe('the words when there is no frame', () => {
  it('say a Disabled camera has no picture, whatever its health', () => {
    expect(noFrameWords(true, health('live'))).toBe('No picture while the camera is disabled.');
    expect(noFrameWords(true, undefined)).toBe(NO_FRAME_WORDS.disabled);
  });
  it.each([
    ['connecting', 'Connecting to the camera…'],
    ['stalled', 'The camera isn’t sending pictures.'],
    ['offline', 'The camera isn’t sending pictures.'],
    ['auth_failed', 'The camera rejected its password.'],
    ['refused', 'The camera refused the connection.'],
    ['unsupported', 'The camera’s video isn’t supported.'],
    ['live', 'No picture yet.'],
  ] as const)('come from the frame stream’s health: %s', (state, words) => {
    expect(noFrameWords(false, health(state))).toBe(words);
  });
  it('wait for a picture before there is any health, or for a state this client does not know', () => {
    expect(noFrameWords(false, undefined)).toBe('No picture yet.');
    expect(noFrameWords(false, health('dormant' as StreamState))).toBe('No picture yet.');
  });
  it('follow the sub stream, or the main stream of a camera with no sub', () => {
    expect(frameStream(health('offline', 'live')).state).toBe('offline');
    expect(noFrameWords(false, health('offline', 'live'))).toBe(NO_FRAME_WORDS.notSending);
    expect(frameStream(health('disabled', 'stalled')).state).toBe('stalled');
    expect(noFrameWords(false, health('disabled', 'stalled'))).toBe(NO_FRAME_WORDS.notSending);
    expect(noFrameWords(false, health('disabled', 'connecting'))).toBe(NO_FRAME_WORDS.connecting);
  });
});

describe('when the frame is asked for again', () => {
  it('is every refresh when the caller refreshes, frame or not', () => {
    expect(nextLook(10_000, true, 0, 10_000, 3)).toBe(10_000);
    expect(nextLook(10_000, false, 7, 10_000, 3)).toBe(10_000);
  });
  it('is never once a thumbnail looked up once has its frame', () => {
    expect(nextLook(0, true, 0, 10_000, 3)).toBeNull();
  });
  it('is a retry after an answer without a frame, three in a row at most', () => {
    expect([1, 2, 3, 4].map((missed) => nextLook(0, false, missed, 10_000, 3))).toEqual([10_000, 10_000, 10_000, null]);
  });
});

describe('when the page can’t vouch for a frame', () => {
  it('is never while the connection is up, access is current and the tab is shown', () => {
    expect(pausedWords(false, 'current', true)).toBeNull();
  });
  it('says the server can’t be reached while the connection is down, whatever else holds', () => {
    expect(pausedWords(true, 'current', true)).toBe('No picture while the server can’t be reached.');
    expect(pausedWords(true, 'checking', false)).toBe(NO_FRAME_WORDS.noServer);
  });
  it('says access is being checked, or couldn’t be', () => {
    expect(pausedWords(false, 'checking', true)).toBe('Checking access…');
    expect(pausedWords(false, 'check-failed', true)).toBe('Access couldn’t be checked.');
  });
  it('says it is paused while the tab is hidden', () => {
    expect(pausedWords(false, 'current', false)).toBe('Paused while the page is hidden.');
  });
  it('trusts a shown frame for 25 s, longer than two of the 10 s refreshes', () => {
    expect(FRAME_TRUST_MS).toBe(25_000);
    expect(FRAME_TRUST_MS).toBeGreaterThan(2 * 10_000);
  });
});

describe('the access a thumbnail goes by', () => {
  it('is the session’s, while the grants are read', () => {
    for (const access of ['current', 'checking', 'check-failed']) expect(thumbnailAccess(access, true)).toBe(access);
  });
  it('is being checked from a mirror reset until the grants are read again', () => {
    expect(thumbnailAccess('current', false)).toBe('checking');
    expect(thumbnailAccess('checking', false)).toBe('checking');
  });
  it('keeps a failed check as it is, though the grants are not read yet', () => {
    expect(thumbnailAccess('check-failed', false)).toBe('check-failed');
    expect(pausedWords(false, thumbnailAccess('check-failed', false), true)).toBe('Access couldn’t be checked.');
  });
});

describe('how long a look is waited for', () => {
  it('is past the server’s own 5 s bound, and short of the trust window', () => {
    expect(LOOK_DEADLINE_MS).toBe(8_000);
    expect(LOOK_DEADLINE_MS).toBeGreaterThan(5_000);
    expect(LOOK_DEADLINE_MS).toBeLessThan(FRAME_TRUST_MS);
  });
});
