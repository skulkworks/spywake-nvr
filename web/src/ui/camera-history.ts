// Which of this app's pages comes before the current history entry, so back on the camera screen can take one step
// back to the grid when that is where the person came from, and replace the address with the grid when it is not
// (a link or a typed address): back never leaves the app. The router keeps no state in history entries and tells
// its listeners how each entry was reached (pushed, replaced, or moved to through history), so each entry the app
// makes or arrives at is stamped here with the screen before it, kept in `history.state` across reloads and back
// and forward. Nothing here reads `history.length`, which does not grow when a push drops forward entries or
// history is at its limit.
import { subscribeRoute, type Route, type RouteChange } from './router';

/** The stamp kept in an entry's `history.state`, beside whatever other keys it holds. */
export type HistoryStamp = { readonly swPrevious: string | null };

/** The stamp in a history entry's state, or undefined when it has none (an entry this app has not seen). */
export function readStamp(state: unknown): string | null | undefined {
  if (typeof state !== 'object' || state === null || !('swPrevious' in state)) return undefined;
  const value = (state as { swPrevious: unknown }).swPrevious;
  return typeof value === 'string' ? value : value === null ? null : undefined;
}

/** `state` with the stamp set and every other key it holds kept. */
export function withStamp(state: unknown, previous: string | null): object {
  const kept = typeof state === 'object' && state !== null && !Array.isArray(state) ? state : {};
  return { ...kept, swPrevious: previous } satisfies HistoryStamp;
}

/**
 * The screen before an entry. Pushed: the screen that was current (the entry before it is that one, whatever
 * forward entries the push dropped and however long history is). Replaced: it takes the place of the last entry,
 * so the screen before that one. Moved to through history, or loaded: its stamp, or nothing known when it has none.
 */
export function previousFor(change: RouteChange | 'load', state: unknown, last: { screen: string | null; previous: string | null }): string | null {
  if (change === 'push') return last.screen;
  if (change === 'replace') return last.previous;
  return readStamp(state) ?? null;
}

type HistoryHost = { readonly history: Pick<History, 'state' | 'replaceState'> };

/** Follows the app's history entries from the page's load; one for the page, made when this module loads. */
export class HistoryWatch {
  private screen: string | null;
  private previousScreen: string | null;

  constructor(
    private readonly host: HistoryHost,
    initial: Route,
    subscribe: (listener: (route: Route, change: RouteChange) => void) => () => void,
  ) {
    this.screen = initial.screen;
    this.previousScreen = previousFor('load', host.history.state, { screen: null, previous: null });
    this.stamp();
    subscribe((route, change) => this.seen(route, change));
  }

  /** The screen of this app's page before the current entry, or null when none is known. */
  get previous(): string | null { return this.previousScreen; }

  private seen(route: Route, change: RouteChange) {
    this.previousScreen = previousFor(change, this.host.history.state, { screen: this.screen, previous: this.previousScreen });
    this.screen = route.screen;
    this.stamp();
  }

  private stamp() {
    const { history } = this.host;
    if (readStamp(history.state) === this.previousScreen) return;
    try {
      history.replaceState(withStamp(history.state, this.previousScreen), '');
    } catch {
      // A browser refusing to write history (too many writes) loses only the stamp: back then goes to the grid.
    }
  }
}

let watch: HistoryWatch | null = null;

/** Starts following history for this page (once); the camera screen's module calls it as the app loads, before any navigation. */
export function watchHistory(currentRoute: () => Route): HistoryWatch {
  watch ??= new HistoryWatch(window, currentRoute(), subscribeRoute);
  return watch;
}

/** The screen before the current entry, as the page's watch knows it. */
export function previousScreen(): string | null {
  return watch?.previous ?? null;
}
