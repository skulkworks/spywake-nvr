// Where the events list was, kept in the Events history entry's own state (`history.state.swEventsPlace`) so that
// coming back to the entry after the page was loaded again (a reload of the camera opened from it, then Back) draws
// the same extent at the same offset. It belongs to one sign-in (the principal) and one list (the filters and days):
// another sign-in, or the same entry with other filters, starts at the top. Every other key of the entry's state is
// kept (the camera screen's history stamp lives there too).

export type EventsPlace = {
  readonly principal: string;
  /** The list's filters and days, as the screen keys them. */
  readonly key: string;
  readonly pages: number;
  readonly scrollTop: number;
};

const KEY = 'swEventsPlace';

/** `state` with the place set and every other key it holds kept. */
export function withPlace(state: unknown, place: EventsPlace): object {
  const kept = typeof state === 'object' && state !== null && !Array.isArray(state) ? state : {};
  return { ...kept, [KEY]: place };
}

/** The place kept in an entry for this sign-in and this list, or null. */
export function placeIn(state: unknown, principal: string, key: string): { pages: number; scrollTop: number } | null {
  if (typeof state !== 'object' || state === null || !(KEY in state)) return null;
  const place = (state as Record<string, unknown>)[KEY];
  if (typeof place !== 'object' || place === null) return null;
  const { principal: owner, key: list, pages, scrollTop } = place as Record<string, unknown>;
  if (owner !== principal || list !== key) return null;
  if (typeof pages !== 'number' || !Number.isInteger(pages) || pages < 1) return null;
  if (typeof scrollTop !== 'number' || !Number.isFinite(scrollTop) || scrollTop < 0) return null;
  return { pages, scrollTop };
}
