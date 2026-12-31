// Search on the Events screen: what the address asks for (`q`, words, or `like`, an event
// to find similar ones to), which days it looks at, and the words on the screen. The apps have the same rules
// (`EventSearch.swift`); both are tested from `shared-fixtures/event-search.json`. Plain TypeScript.
import type { IncidentItem } from '../../lib/sw/api';
import { plainKey, type PlainKeyEvent } from '../keys';
import { parseWords, type EventsQuery } from '../router';
import { formatDayLabel, formatTime, zonedParts } from '../timeline/timezone';

export const SEARCH_CAPABILITY = 'incidents.search';
/** A search starts on Return, or this long after the last letter. */
export const TYPING_PAUSE_MS = 500;
/** `total` stops counting here. */
const MOST_COUNTED = 1_000;

export type EventSearch = { readonly kind: 'words'; readonly words: string } | { readonly kind: 'like'; readonly id: string };

/** What was typed as it is asked: without the spaces round it, at most 200 characters; null when nothing is left. */
export const wordsAsked = (typed: string): string | null => parseWords(typed) ?? null;

/** The search an address asks for; words win over an event to be like. */
export function searchOf(query: Pick<EventsQuery, 'q' | 'like'>): EventSearch | null {
  if (query.q) return { kind: 'words', words: query.q };
  return query.like ? { kind: 'like', id: query.like } : null;
}

/** The address with this search in place of any other, or without one. The days, classes, cameras and event stay. */
export function withSearch(query: EventsQuery, search: EventSearch | null): EventsQuery {
  const { q: _q, like: _like, ...rest } = query;
  if (!search) return rest;
  return search.kind === 'words' ? { ...rest, q: search.words } : { ...rest, like: search.id };
}

/** "8 · red van · All cameras · 30 days". Find similar has no count: its cut-off lets nearly everything through. `classes` is '' when none is chosen. */
export function searchSummary(search: EventSearch, total: number | null, classes: string, cameras: string, days: string): string {
  const count = search.kind === 'like' || total === null ? null : total >= MOST_COUNTED ? '1,000+' : String(total);
  return [count, search.kind === 'words' ? search.words : 'Like this event', classes, cameras, days].filter(Boolean).join(' · ');
}

/** `days`: "30 days", "Today", "Wed 23 Dec" or "4 days", as in the summary; `classes` '' and `cameras` '' when none is chosen. */
export function nothingFound(search: EventSearch, classes: string, cameras: string, days: string): { readonly title: string; readonly detail: string } {
  const when = days === '30 days' ? 'the last 30 days' : /^\d+ days$/.test(days) ? 'those days' : days === 'Today' || days === 'Yesterday' ? days.toLowerCase() : days;
  const what = `${search.kind === 'like' ? 'other event' : 'event'}${classes ? ` with ${classes}` : ''}`;
  const close = `No ${what} from ${when} on ${cameras || 'your cameras'} comes close.`;
  return search.kind === 'like'
    ? { title: 'Nothing looks like this event', detail: close }
    : { title: `Nothing looks like “${search.words}”`, detail: `${close} Search goes by what the picture shows, so plain words for things and colours work best.` };
}

const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];

/** "3 December", or for today the time and "today": where the server has got to, going back through older events. */
export function reachedText(searchedFromUs: number, nowUs: number, timeZone: string): string {
  if (formatDayLabel(searchedFromUs, nowUs, timeZone) === 'Today') return `${formatTime(searchedFromUs, timeZone)} today`;
  const at = zonedParts(searchedFromUs, timeZone);
  return `${at.day} ${MONTHS[at.month - 1]}`;
}

/** The line over the results while older events in the days searched can't be found yet, or null. `fromUs`: where those days start. */
export function stillFilling(searchedFromUs: number | null, fromUs: number, nowUs: number, timeZone: string): string | null {
  if (searchedFromUs === null || searchedFromUs <= fromUs) return null;
  return `Events before ${reachedText(searchedFromUs, nowUs, timeZone)} can’t be searched yet.`;
}

/** The day under a result's time: "Today", "Yesterday" or "Wed 23 Dec". */
export const resultDay = formatDayLabel;

/** The server goes through an event once it has ended or has been open this long. */
const OPEN_FOR_US = 60_000_000;

/** Why Find similar is off for an event, or null where it can be asked. */
export function similarOff(item: Pick<IncidentItem, 'snapshot' | 'start_us' | 'end_us'>, nowUs: number): string | null {
  if (!item.snapshot) return 'This event has no picture to go by.';
  return item.end_us == null && nowUs - item.start_us < OPEN_FOR_US ? 'This event has only just begun. Try again in a minute.' : null;
}

/** Whether a press goes to the search field: ⌘F or Ctrl-F anywhere, `/` where nobody is typing. */
export function opensSearch(event: PlainKeyEvent, typing: boolean): boolean {
  // Some keyboards have / on Shift.
  if (plainKey({ ...pressOf(event), repeat: event.repeat, shiftKey: false }, '/')) return !typing;
  return (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'f' && !event.altKey && !event.shiftKey && !event.repeat && !event.isComposing;
}

export type SearchFieldKey = 'search' | 'clear' | 'leave' | 'older' | 'newer';

/** What a key pressed in the search field does, or null for what the field itself does with it. `like`: there is an event to be like. */
export function searchFieldKey(event: PlainKeyEvent, typed: string, like: boolean): SearchFieldKey | null {
  if (plainKey(event, 'Enter')) return 'search';
  if (plainKey(event, 'Escape')) return typed || like ? 'clear' : 'leave';
  if (plainKey(event, 'Backspace')) return !typed && like ? 'clear' : null;
  // Held down they go on through the results.
  const held = { ...pressOf(event), repeat: false };
  return plainKey(held, 'ArrowDown') ? 'older' : plainKey(held, 'ArrowUp') ? 'newer' : null;
}

const pressOf = ({ key, ctrlKey, metaKey, altKey, shiftKey, isComposing }: PlainKeyEvent): PlainKeyEvent => ({ key, ctrlKey, metaKey, altKey, shiftKey, isComposing });
