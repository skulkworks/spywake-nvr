// What the window draws for each pairing of the session's phase and the route's screen. Every pairing draws
// something; the lists below and the switch are checked by the compiler, so a new phase or screen needs a row here.
import type { Route } from './router';
import type { SessionState } from './session';

/** The brand on black, the plain Retry, the sign-in screen, the frame, or the frame under the signed-out sheet. */
export type View = 'brand' | 'retry' | 'sign-in' | 'frame' | 'sheet';
export type Phase = SessionState['phase'];
export type Screen = Route['screen'];

export const PHASES = ['loading', 'unreachable', 'signed-out', 'signed-in', 'ended'] as const satisfies readonly Phase[];
export const SCREENS = ['grid', 'sign-in', 'camera', 'events', 'settings', 'not-found'] as const satisfies readonly Screen[];

export function viewFor(phase: Phase, screen: Screen): View {
  switch (phase) {
    case 'loading':
      return 'brand';
    case 'unreachable':
      return 'retry';
    case 'signed-out':
      // Any address shows the sign-in screen while SessionRoot replaces it with /sign-in?next=….
      return 'sign-in';
    case 'signed-in':
      // On /sign-in only for the moment before SessionRoot replaces it with the wanted address.
      return screen === 'sign-in' ? 'brand' : 'frame';
    case 'ended':
      // Back to /sign-in with the sheet up shows the sign-in screen; signing in there goes to the wanted address.
      return screen === 'sign-in' ? 'sign-in' : 'sheet';
    default: {
      const unknown: never = phase;
      return unknown;
    }
  }
}
