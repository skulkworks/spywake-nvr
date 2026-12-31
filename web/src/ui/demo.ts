// The words of a visit to a demo server. The apps say the same.
import type { Result } from '../lib/sw/control';

/** The reason a demo server gives with its 401: whoever has no account may visit. */
export const DEMO_REASON = 'demo';

export const DEMO = {
  name: 'Demo Home',
  about: 'Look around a made-up home with five cameras. No account needed.',
  start: 'Try the Demo',
  strip: 'This is a demo. The home and its cameras are made up.',
  leave: 'Leave Demo',
  endedTitle: 'Your demo visit has ended',
  endedText: 'A visit lasts a day at most. Start another one to go on looking around.',
  again: 'Start Again',
  retry: 'Try Again',
  away: 'Can’t reach the demo right now. Check this device’s connection, or try again in a little while.',
  full: 'The demo is full right now.',
  visits: 'The demo has had many visits from your network.',
} as const;

/** A wait to be told, not counted down: "about a minute", "about 40 minutes", "about an hour". */
export function aboutTime(seconds: number): string {
  const minutes = Math.ceil(seconds / 60);
  if (minutes <= 1) return 'about a minute';
  return minutes < 60 ? `about ${minutes} minutes` : 'about an hour';
}

/** Why a visit didn't begin. */
export function visitProblem(result: Exclude<Result<unknown>, { ok: true }>): string {
  if (result.kind !== 'api' || result.status !== 429) return DEMO.away;
  const why = result.error.reason === 'demo_visits' ? DEMO.visits : DEMO.full;
  return `${why} Try again in ${aboutTime(result.retryAfter ?? 60)}.`;
}
