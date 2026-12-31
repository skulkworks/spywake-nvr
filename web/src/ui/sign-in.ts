// Plain helpers for signing in: the code as typed, the address to come back to, and the sentences for each problem.
import { formatRoute, parseRoute, type Route } from './router';

/** The query key on `/sign-in` that carries the address someone asked for while signed out. */
const WANTED_KEY = 'next';

/**
 * The invitation code as the recorder expects it. Codes are URL-safe base64 with no spaces, so every space and
 * line break is dropped: one pasted with spaces or a line break around it, or wrapped across lines, still works.
 */
export const normalizeCode = (typed: string): string => typed.replace(/\s+/g, '');

/** The longest address `next` may carry; anything longer means the grid. */
export const WANTED_MAX_LENGTH = 2048;
const RETURN_SCREENS: ReadonlySet<Route['screen']> = new Set(['grid', 'camera', 'events', 'settings']);

/**
 * Only one of the application's own screens is followed after signing in: the grid, a camera, events or settings.
 * Anything else means the grid: an address the router does not know (which covers other origins, `/v0/…` and
 * `/assets/…`), any control character (browsers drop tabs and line breaks from addresses, so `/\t/host` would
 * reach another origin), or more than WANTED_MAX_LENGTH characters.
 */
function safeWanted(raw: string): string {
  if (raw.length > WANTED_MAX_LENGTH || !raw.startsWith('/') || /[\u0000-\u001f\u007f-\u009f]/.test(raw)) return '/';
  const route = parseRoute(raw);
  if (!RETURN_SCREENS.has(route.screen)) return '/';
  try {
    const address = formatRoute(route);
    return address.length <= WANTED_MAX_LENGTH ? address : '/';
  } catch {
    return '/';
  }
}

/** The sign-in address for someone who asked for `wanted` while signed out. The grid needs no reminder. */
export function signInAddress(wanted: string): string {
  const target = safeWanted(wanted);
  return target === '/' ? '/sign-in' : formatRoute({ screen: 'sign-in', extra: [[WANTED_KEY, target]] });
}

/** Where someone on the sign-in route goes once signed in: the address carried in its query, or the grid. */
export function wantedAddress(route: Route): string {
  const raw = route.screen === 'sign-in' ? route.extra?.find(([key]) => key === WANTED_KEY)?.[1] : undefined;
  return raw === undefined ? '/' : safeWanted(raw);
}

export type SignInProblem = 'wrong' | 'used' | 'expired' | 'rate-limited' | 'unreachable' | 'failed';

/** The sentence shown next to the field. A rate limit's sentence is split around its countdown (see `waitText`). */
export const PROBLEM_TEXT: Readonly<Record<Exclude<SignInProblem, 'rate-limited'>, string>> = {
  wrong: 'That code didn’t work. Check it, or ask the owner for a new one: codes last five minutes.',
  used: 'That code has already been used. Each code works once, so ask the owner for a new one.',
  expired: 'That code has expired; codes last five minutes. Ask the owner for a new one.',
  unreachable: 'Can’t reach the server. Check this device’s connection, then try again.',
  failed: 'The server couldn’t sign this browser in just now. Try again in a moment.',
};

export const RATE_LIMIT_TEXT = 'Too many tries. Try again in';

/** What a screen reader hears when a wait ends. */
export const WAIT_OVER_TEXT = 'You can try again now.';

type FormProblem = { readonly problem: SignInProblem | null; readonly waitSeconds: number };

/**
 * What a screen reader should hear as the form changes from `previous` to `next`: a problem's sentence when it
 * appears (a wait's with its first count), WAIT_OVER_TEXT when a wait ends, '' when a problem clears, and null
 * (say nothing new) while a countdown ticks or nothing has changed.
 */
export function announcement(previous: FormProblem, next: FormProblem): string | null {
  if (next.problem === 'rate-limited') {
    return previous.problem === 'rate-limited' ? null : `${RATE_LIMIT_TEXT} ${waitText(next.waitSeconds)}.`;
  }
  if (previous.problem === 'rate-limited') return next.problem ? PROBLEM_TEXT[next.problem] : WAIT_OVER_TEXT;
  if (next.problem === previous.problem) return null;
  return next.problem ? PROBLEM_TEXT[next.problem] : '';
}

/** The countdown after `RATE_LIMIT_TEXT`, in whole seconds as the recorder gives them. */
export const waitText = (seconds: number): string => `${Math.max(0, Math.ceil(seconds))} s`;
