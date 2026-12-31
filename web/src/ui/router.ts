// Plain-TypeScript router for the web client. Parsing, formatting and click checks touch no browser globals.

export type QueryPair = readonly [key: string, value: string];
type GridQuery = { ov?: boolean; t?: number };
/** `pick`: `row` when `ev` was opened from a row of a list, which Save event then saves whole. */
/** `panel`: the timeline is up. `events`: the camera's events are shown beside the picture. Each is on its own. */
export type CameraQuery = { t?: number; ev?: string; pick?: 'row'; panel?: boolean; events?: boolean };
type EventsDays = 'all' | readonly string[];
/** `q`: a search in words, and `like`: the event to find similar ones to. With either, no `days` means all of them. */
export type EventsQuery = { days?: EventsDays; classes?: readonly string[]; cams?: readonly string[]; q?: string; like?: string; ev?: string };

export type Route =
  | { screen: 'grid'; query: GridQuery; extra?: readonly QueryPair[] }
  | { screen: 'sign-in'; password?: 'setup' | 'reset'; extra?: readonly QueryPair[] }
  | { screen: 'camera'; id: string; query: CameraQuery; extra?: readonly QueryPair[] }
  | { screen: 'events'; query: EventsQuery; extra?: readonly QueryPair[] }
  | { screen: 'settings'; segments: readonly string[]; extra?: readonly QueryPair[] }
  | { screen: 'not-found'; pathname: string; extra?: readonly QueryPair[] };

const SEGMENT = /^[A-Za-z0-9-]{1,64}$/;
const CLASS_NAME = /^[a-z][a-z0-9-]{0,31}$/;
const ISO_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;
const ISO_TIMESTAMP =
  /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?(Z|([+-])(\d{2}):(\d{2}))$/;

/** A path segment in a page address: 1 to 64 characters from A-Z, a-z, 0-9 and -. */
export const isValidSegment = (value: string): boolean => SEGMENT.test(value);

function validCalendarDate(y: number, m: number, d: number): boolean {
  if (m < 1 || m > 12 || d < 1 || d > 31) return false;
  const date = new Date(Date.UTC(y, m - 1, d));
  return date.getUTCFullYear() === y && date.getUTCMonth() === m - 1 && date.getUTCDate() === d;
}

const isValidDate = (s: string): boolean => {
  const m = ISO_DATE.exec(s);
  return m !== null && validCalendarDate(Number(m[1]), Number(m[2]), Number(m[3]));
};

function listCodec(valid: (item: string) => boolean) {
  const clean = (items: readonly string[]): string[] | undefined => {
    const out = new Set<string>();
    for (const item of items) if (valid(item)) out.add(item);
    return out.size ? [...out].sort() : undefined;
  };
  return {
    parse: (raw: string): readonly string[] | undefined => (raw ? clean(raw.split(',')) : undefined),
    format: (items: readonly string[] | undefined): string | undefined =>
      items?.length ? clean(items)?.join(',') : undefined,
  };
}

/** Parse `t` (picture time): non-negative integer microseconds or ISO-8601 timestamp with timezone. */
export function parseTimeUs(raw: string): number | undefined {
  if (/^\d+$/.test(raw)) {
    const us = Number(raw);
    return Number.isSafeInteger(us) && us >= 0 ? us : undefined;
  }
  const m = ISO_TIMESTAMP.exec(raw);
  if (!m) return undefined;
  const [y, mo, d, h, mi, s] = m.slice(1, 7).map(Number);
  if (!validCalendarDate(y, mo, d) || h > 23 || mi > 59 || s > 59) return undefined;
  let offsetSec = 0;
  if (m[8] !== 'Z') {
    const offH = Number(m[10]), offM = Number(m[11]);
    if (offH > 23 || offM > 59) return undefined;
    offsetSec = (m[9] === '+' ? 1 : -1) * (offH * 3600 + offM * 60);
  }
  const micros = m[7] ? Number(m[7].slice(0, 6).padEnd(6, '0')) : 0;
  const us = (Date.UTC(y, mo - 1, d, h, mi, s) - offsetSec * 1000) * 1000 + micros;
  return Number.isSafeInteger(us) && us >= 0 ? us : undefined;
}

export const formatTimeUs = (us: number | undefined): string | undefined =>
  us !== undefined && Number.isSafeInteger(us) && us >= 0 ? String(us) : undefined;
export const parseEventId = (raw: string): string | undefined => (isValidSegment(raw) ? raw : undefined);
export const formatEventId = (id: string | undefined): string | undefined =>
  id !== undefined && isValidSegment(id) ? id : undefined;
/** A switch in the address: `1` when on, absent when off; any other value reads as off. */
const parseFlag = (raw: string): boolean | undefined => (raw === '1' ? true : undefined);
const formatFlag = (on: boolean | undefined): string | undefined => (on === true ? '1' : undefined);
const parsePick = (raw: string): 'row' | undefined => (raw === 'row' ? 'row' : undefined);
const formatPick = (pick: 'row' | undefined): string | undefined => (pick === 'row' ? 'row' : undefined);
export const parsePanel = parseFlag;
export const formatPanel = formatFlag;

const dateList = listCodec(isValidDate);
export const parseDays = (raw: string): EventsDays | undefined => (raw === 'all' ? 'all' : dateList.parse(raw));
export const formatDays = (days: EventsDays | undefined): string | undefined =>
  days === 'all' ? 'all' : dateList.format(days);

const classList = listCodec((s) => CLASS_NAME.test(s));
export const { parse: parseClasses, format: formatClasses } = classList;

const camList = listCodec(isValidSegment);
export const { parse: parseCams, format: formatCams } = camList;

/** The words of a search: 1 to 200 characters, without the spaces round them. */
export const parseWords = (raw: string): string | undefined => [...raw.trim()].slice(0, 200).join('').trim() || undefined;
export const formatWords = (words: string | undefined): string | undefined => {
  const kept = words === undefined ? undefined : parseWords(words);
  return kept === undefined ? undefined : encodeURIComponent(kept);
};

type QueryField<T> = {
  [K in keyof T & string]: {
    key: K;
    parse: (raw: string) => T[K] | undefined;
    format: (value: T[K] | undefined) => string | undefined;
  };
}[keyof T & string];

/** The grid's timeline toggle and shared recorded time. */
const GRID_QUERY: readonly QueryField<GridQuery>[] = [
  { key: 'ov', parse: parseFlag, format: formatFlag },
  { key: 't', parse: parseTimeUs, format: formatTimeUs },
];

const CAMERA_QUERY: readonly QueryField<CameraQuery>[] = [
  { key: 't', parse: parseTimeUs, format: formatTimeUs },
  { key: 'ev', parse: parseEventId, format: formatEventId },
  { key: 'pick', parse: parsePick, format: formatPick },
  { key: 'panel', parse: parsePanel, format: formatPanel },
  { key: 'events', parse: parseFlag, format: formatFlag },
];

const EVENTS_QUERY: readonly QueryField<EventsQuery>[] = [
  { key: 'days', parse: parseDays, format: formatDays },
  { key: 'classes', parse: parseClasses, format: formatClasses },
  { key: 'cams', parse: parseCams, format: formatCams },
  { key: 'q', parse: parseWords, format: formatWords },
  { key: 'like', parse: parseEventId, format: formatEventId },
  { key: 'ev', parse: parseEventId, format: formatEventId },
];

function collectExtra(params: URLSearchParams, known?: ReadonlySet<string>): QueryPair[] | undefined {
  const extra: QueryPair[] = [];
  for (const [key, value] of params) if (!known?.has(key)) extra.push([key, value]);
  return extra.length ? extra : undefined;
}

/**
 * Older names for a key, read when the key itself is absent and never written. Notification links from the server
 * (`crates/sw-rules/src/notify.rs`) name the event `incident`: `/events?incident=<id>`.
 */
const LEGACY_KEYS: Readonly<Record<string, string>> = { ev: 'incident' };

function parseQuery<T extends Record<string, unknown>>(
  params: URLSearchParams,
  fields: readonly QueryField<T>[],
): { query: T; extra: QueryPair[] | undefined } {
  const query: Record<string, unknown> = {};
  const known = new Set<string>();
  for (const field of fields) {
    known.add(field.key);
    const legacy = LEGACY_KEYS[field.key];
    if (legacy) known.add(legacy);
    const raw = params.get(field.key) ?? (legacy ? params.get(legacy) : null);
    if (raw !== null) {
      const value = field.parse(raw);
      if (value !== undefined) query[field.key] = value;
    }
  }
  return { query: query as T, extra: collectExtra(params, known) };
}

function formatQuery<T extends Record<string, unknown>>(
  query: T | undefined,
  fields: readonly QueryField<T>[],
  extra?: readonly QueryPair[],
): string {
  const parts: string[] = [];
  if (query) {
    for (const field of fields) {
      const formatted = (field.format as (v: unknown) => string | undefined)(query[field.key]);
      if (formatted !== undefined) parts.push(`${field.key}=${formatted}`);
    }
  }
  if (extra) for (const [key, value] of extra) parts.push(new URLSearchParams([[key, value]]).toString());
  return parts.length ? '?' + parts.join('&') : '';
}

/**
 * Parse a pathname (with optional query string) into a typed Route.
 * Every route below must match `/` plus `PAGES` in `crates/sw-serve/src/web.rs`.
 * For repeated known keys, the first occurrence wins and repeats are dropped; comma-separated lists keep valid items and drop invalid ones.
 */
export function parseRoute(address: string): Route {
  const noHash = address.split('#', 1)[0];
  const q = noHash.indexOf('?');
  const pathname = q === -1 ? noHash : noHash.slice(0, q);
  const params = new URLSearchParams(q === -1 ? '' : noHash.slice(q + 1));

  if (pathname === '/') return { screen: 'grid', ...parseQuery<GridQuery>(params, GRID_QUERY) };
  if (pathname === '/password/setup' || pathname === '/password/reset') {
    return { screen: 'sign-in', password: pathname === '/password/setup' ? 'setup' : 'reset' };
  }
  if (pathname === '/sign-in') return { screen: 'sign-in', extra: collectExtra(params) };
  if (pathname === '/events') return { screen: 'events', ...parseQuery(params, EVENTS_QUERY) };
  if (pathname === '/settings') return { screen: 'settings', segments: [], extra: collectExtra(params) };
  if (pathname.startsWith('/settings/')) {
    const segments = pathname.slice('/settings/'.length).split('/');
    if (segments.every(isValidSegment)) return { screen: 'settings', segments, extra: collectExtra(params) };
  }
  if (pathname.startsWith('/camera/')) {
    const id = pathname.slice('/camera/'.length);
    if (isValidSegment(id)) return { screen: 'camera', id, ...parseQuery(params, CAMERA_QUERY) };
  }
  return { screen: 'not-found', pathname, extra: collectExtra(params) };
}

/** Format a Route into its canonical address string. Throws on invalid camera id or settings segments. */
export function formatRoute(route: Route): string {
  switch (route.screen) {
    case 'grid':
      return '/' + formatQuery(route.query, GRID_QUERY, route.extra);
    case 'sign-in':
      return route.password ? '/password/' + route.password : '/sign-in' + formatQuery(undefined, [], route.extra);
    case 'camera':
      if (!isValidSegment(route.id)) throw new RangeError(`Invalid camera id: ${route.id}`);
      return `/camera/${route.id}` + formatQuery(route.query, CAMERA_QUERY, route.extra);
    case 'events':
      return '/events' + formatQuery(route.query, EVENTS_QUERY, route.extra);
    case 'settings':
      for (const seg of route.segments) {
        if (!isValidSegment(seg)) throw new RangeError(`Invalid settings segment: ${seg}`);
      }
      return (route.segments.length ? '/settings/' + route.segments.join('/') : '/settings') +
        formatQuery(undefined, [], route.extra);
    case 'not-found':
      return route.pathname + formatQuery(undefined, [], route.extra);
  }
}

type ClickCheckEvent = {
  defaultPrevented: boolean; button: number;
  metaKey: boolean; ctrlKey: boolean; shiftKey: boolean; altKey: boolean;
};

type ClickCheckAnchor = {
  href: string; rawHref: string | null; target: string; hasDownload: boolean;
};

/**
 * Decide whether the router should handle a click on an `<a>` without a page load.
 * Modified clicks, non-primary buttons, download/target links, fragments, other origins and non-app routes stay with the browser.
 */
export function shouldInterceptClick(
  event: ClickCheckEvent,
  anchor: ClickCheckAnchor,
  currentOrigin: string,
): string | null {
  if (event.defaultPrevented || event.button !== 0) return null;
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return null;
  if (anchor.hasDownload || (anchor.target && anchor.target !== '_self')) return null;
  if (!anchor.rawHref || anchor.rawHref.startsWith('#')) return null;
  let url: URL;
  try { url = new URL(anchor.href, currentOrigin); } catch { return null; }
  if (url.origin !== currentOrigin || url.hash) return null;
  const address = url.pathname + url.search;
  return parseRoute(address).screen === 'not-found' ? null : address;
}

// --- Browser history integration ---

/**
 * How the current entry was reached: `push` added it (dropping any forward entries), `replace` put it in the
 * place of the last one (or left the address as it was), `pop` moved to it through history (back or forward).
 */
export type RouteChange = 'push' | 'replace' | 'pop';
type Listener = (route: Route, change: RouteChange) => void;
const listeners = new Set<Listener>();
let popstateBound = false;

const currentAddress = (): string => location.pathname + location.search;
let lastChange: RouteChange | null = null;
let lastArrival = false;
const notify = (change: RouteChange, arrival = false): void => {
  lastChange = change;
  lastArrival = arrival;
  const route = currentRoute();
  for (const fn of listeners) fn(route, change);
};

/** How the current entry was reached by the last change this page saw; null before any (a page just loaded). */
export const lastRouteChange = (): RouteChange | null => lastChange;
/** Whether the last change was the page's own arrival at an address after signing in (`replace` with `arrival`): it took the entry's place, but the person has just come to this address. */
export const lastRouteWasArrival = (): boolean => lastArrival;

export const currentRoute = (): Route => parseRoute(currentAddress());

export function subscribeRoute(listener: Listener): () => void {
  if (!popstateBound && typeof window !== 'undefined') {
    popstateBound = true;
    window.addEventListener('popstate', () => notify('pop'));
  }
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

function updateHistory(to: Route | string, replaceEntry: boolean, keepState = false, arrival = false): void {
  const target = formatRoute(typeof to === 'string' ? parseRoute(to) : to);
  const moved = target !== currentAddress();
  if (moved) {
    if (replaceEntry) history.replaceState(keepState ? history.state : null, '', target);
    else history.pushState(null, '', target);
  }
  notify(moved && !replaceEntry ? 'push' : 'replace', arrival);
}

/**
 * Once at start: an address that names its event the older way (a notification's `?incident=`) is written again in
 * the current form (`?ev=`) in the same history entry, so what is bookmarked, shared or remembered is the current form.
 */
export function rewriteLegacyAddress(): void {
  const params = new URLSearchParams(location.search);
  if (!Object.values(LEGACY_KEYS).some((key) => params.has(key))) return;
  const route = currentRoute();
  if (route.screen !== 'events' && route.screen !== 'camera') return;
  const target = formatRoute(route);
  if (target !== currentAddress()) history.replaceState(null, '', target);
}

export const navigate = (to: Route | string): void => updateHistory(to, false);
/** Writes the address in place of the current entry; `keepState` keeps the entry's own state (where a list was scrolled to), which a new address otherwise clears. `arrival` says the person has come to this address (the return from signing in), though it takes the entry's place: `lastRouteWasArrival`. */
export const replace = (to: Route | string, options?: { readonly keepState?: boolean; readonly arrival?: boolean }): void => updateHistory(to, true, options?.keepState ?? false, options?.arrival ?? false);

export function handleLinkClick(event: MouseEvent): void {
  const anchor = event.target instanceof Element ? event.target.closest('a[href]') : null;
  if (!(anchor instanceof HTMLAnchorElement)) return;
  const next = shouldInterceptClick(
    event,
    { href: anchor.href, rawHref: anchor.getAttribute('href'), target: anchor.target, hasDownload: anchor.hasAttribute('download') },
    location.origin,
  );
  if (next === null) return;
  event.preventDefault();
  navigate(next);
}
