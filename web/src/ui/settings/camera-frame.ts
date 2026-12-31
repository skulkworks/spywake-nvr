// What a camera's thumbnail in Settings shows (`CameraStill.svelte`), apart from the component so it is tested
// without a browser:
//
// - whether to ask for the frame at all: only while the camera's health says the stream is live;
// - the words in the empty frame when the server has no frame for the camera, from the camera's health, or when the
//   page can't vouch for a picture (the connection down, access being checked, the tab hidden);
// - when to ask again after asking once, and how long a shown frame is trusted.

import type { Health, StreamHealth, StreamState } from '../../lib/sw/api';

/**
 * The stream a frame comes from, as the server picks it: the sub stream, or the main stream when the camera has no
 * sub (its sub stream's state is then `disabled`).
 */
export function frameStream(health: Health): StreamHealth {
  return health.streams.sub.state === 'disabled' ? health.streams.main : health.streams.sub;
}

/**
 * Whether the frame is worth asking for: only once the camera's health says the frame's stream (`state`, null while
 * its health hasn't arrived, as for a camera just added) is live, and never for a Disabled camera. Otherwise the
 * server would only answer no_frame.
 */
export function frameWanted(disabled: boolean, state: StreamState | null): boolean {
  return !disabled && state === 'live';
}

/** Words in a thumbnail's empty frame. */
export const NO_FRAME_WORDS = {
  disabled: 'No picture while the camera is disabled.',
  waiting: 'No picture yet.',
  connecting: 'Connecting to the camera…',
  notSending: 'The camera isn’t sending pictures.',
  password: 'The camera rejected its password.',
  refused: 'The camera refused the connection.',
  unsupported: 'The camera’s video isn’t supported.',
  stale: 'No recent picture.',
  noServer: 'No picture while the server can’t be reached.',
  checking: 'Checking access…',
  checkFailed: 'Access couldn’t be checked.',
  hidden: 'Paused while the page is hidden.',
} as const;

/**
 * A frame on screen that hasn't been replaced by a newer one within this long is hidden: the
 * page can no longer say it is a recent picture. Lists and pages refresh every 10 s, so a picture in sight is
 * replaced twice over before this.
 */
export const FRAME_TRUST_MS = 25_000;

/**
 * A look not answered within this long is given up: its late answer, if one comes, neither shows
 * a picture nor starts a trust window, and the next look follows on the usual cadence. Longer than the server's own
 * bound on a look (5 s), so only a look held up on its way is given up.
 */
export const LOOK_DEADLINE_MS = 8_000;

/**
 * The access a thumbnail goes by (`'current'`, `'checking'` or `'check-failed'`, as the session's `access`): a failed
 * check as it is; otherwise, from a mirror reset until the grants are read again (`grantsReady` false), being checked,
 * since a picture request names a camera by grant.
 */
export function thumbnailAccess(access: string, grantsReady: boolean): string {
  if (access === 'check-failed') return access;
  return grantsReady ? access : 'checking';
}

/**
 * Why the page can't vouch for a frame just now, in words for the empty frame, or null when it can: the event
 * connection is down, this person's access (`'current'`, `'checking'` or `'check-failed'`) is being checked, or the
 * tab is hidden. No frame is shown or asked for while any holds.
 */
export function pausedWords(connectionDown: boolean, access: string, visible: boolean): string | null {
  if (connectionDown) return NO_FRAME_WORDS.noServer;
  if (access === 'check-failed') return NO_FRAME_WORDS.checkFailed;
  if (access !== 'current') return NO_FRAME_WORDS.checking;
  if (!visible) return NO_FRAME_WORDS.hidden;
  return null;
}

/**
 * Why there is no frame of a camera, in words for the empty frame: a Disabled camera has none, and otherwise its
 * health says why (the frame's stream). A stream that is live with no frame yet, or a state this client does not
 * know, is waiting for one.
 */
export function noFrameWords(disabled: boolean, health: Health | undefined): string {
  if (disabled) return NO_FRAME_WORDS.disabled;
  if (!health) return NO_FRAME_WORDS.waiting;
  switch (frameStream(health).state) {
    case 'connecting':
      return NO_FRAME_WORDS.connecting;
    case 'stalled':
    case 'offline':
      return NO_FRAME_WORDS.notSending;
    case 'auth_failed':
      return NO_FRAME_WORDS.password;
    case 'refused':
      return NO_FRAME_WORDS.refused;
    case 'unsupported':
      return NO_FRAME_WORDS.unsupported;
    case 'disabled':
      return NO_FRAME_WORDS.disabled;
    default:
      return NO_FRAME_WORDS.waiting;
  }
}

/**
 * How long after an answer the frame is asked for again: every `every` ms when the caller refreshes; otherwise (a
 * thumbnail looked up once, as in the camera list) only after an answer without a frame, `retryMs` later, at most
 * `retries` times in a row; `null` for never.
 */
export function nextLook(every: number, gotFrame: boolean, missed: number, retryMs: number, retries: number): number | null {
  if (every > 0) return every;
  if (gotFrame || missed > retries) return null;
  return retryMs;
}
