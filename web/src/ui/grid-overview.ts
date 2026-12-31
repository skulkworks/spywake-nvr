// Whether the all-cameras timeline is open lives in the grid's address (`/?ov=1`), so a reload or a shared link
// opens it, Back from a camera opened from it comes back to the grid with it open, and the top bar's button and the
// grid's keys read and write the one place. Opening and closing it replace the address: a toggle is not a step in
// history, as the camera screen's panel (`panel=1`) is not.
import { writable } from 'svelte/store';
import { currentRoute, formatRoute, replace, type Route } from './router';

/** Whether the address asks for the all-cameras timeline: the grid's, with `ov=1`. */
export function overviewInRoute(route: Route): boolean {
  return route.screen === 'grid' && route.query.ov === true;
}

/**
 * The grid's address with the timeline open or closed, everything else in it kept, or null when the route is not the
 * grid's.
 */
export function addressWithOverview(route: Route, open: boolean): string | null {
  if (route.screen !== 'grid') return null;
  const query = { ...route.query };
  if (open) query.ov = true;
  else delete query.ov;
  return formatRoute({ ...route, query });
}

/**
 * Whether the grid can show the timeline now (signed in, with tiles drawn): the top bar shows its button only then.
 * The grid screen sets it and clears it when it goes.
 */
export const overviewAvailable = writable(false);
export const gridPlaybackTime = writable<number | null>(null);

/** The selected time is shared by the tiles, readout and timeline. Null means live. */
export function gridTimeInRoute(route: Route): number | null {
  return route.screen === 'grid' ? route.query.t ?? null : null;
}

export function addressWithGridTime(route: Route, timeUs: number | null): string | null {
  if (route.screen !== 'grid') return null;
  return formatRoute({ ...route, query: { ...route.query, t: timeUs ?? undefined } });
}

export function setGridTime(timeUs: number | null): void {
  const address = addressWithGridTime(currentRoute(), timeUs);
  if (address !== null) replace(address);
}
