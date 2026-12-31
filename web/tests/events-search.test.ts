// Search on the Events screen: the rules both clients follow, from the fixture the apps' EventSearchTests read too, then
// what the web alone has: the address, the list of results and Settings' words.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import page from '../../crates/sw-api/fixtures/incidents-search.json';
import type { IncidentItem, IncidentSearchPage, IncidentSearchQuery } from '../src/lib/sw/api';
import { filtersFromQuery, isBareEventsQuery, linkedEventDay, queryFromFilters, toggleClass } from '../src/ui/events/browser';
import { nothingFound, opensSearch, resultDay, searchFieldKey, searchSummary, similarOff, stillFilling, wordsAsked, withSearch, type EventSearch } from '../src/ui/events/search';
import { SearchList, type SearchAsk } from '../src/ui/events/search-list';
import { formatRoute, parseRoute, type EventsQuery } from '../src/ui/router';
import { searchNow } from '../src/ui/settings/search-state';
import { setTimeFormat } from '../src/ui/time-format';
import { CAM1, CAM2, FakeClock, FakeFetch } from './events-fakes';

type Shared = {
  zone: string; now: string;
  days: { name: string; before: string; steps: string[]; looksAt: string; after: string }[];
  summary: { words: string | null; total: number | null; classes: string; cameras: string; days: string; says: string }[];
  nothing: { words: string | null; classes: string; camera: string | null; cameras: number; day: string; title: string; detail: string }[];
  note: { name: string; searchedFrom: string | null; from: string; says: string | null }[];
  rowDay: { at: string; says: string }[];
  similar: { name: string; picture: boolean; started: string; ended: boolean; off: string | null }[];
  words: { typed: string; asks: string | null }[];
};
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/event-search.json', import.meta.url), 'utf8')) as Shared;
const us = (iso: string) => Date.parse(iso) * 1_000;
const now = us(shared.now), today = '2026-12-27', zone = shared.zone;
const like: EventSearch = { kind: 'like', id: 'an-event' };
const searchFor = (words: string | null): EventSearch => (words === null ? like : { kind: 'words', words });

describe('the days a search looks at', () => {
  const dayOf = (name: string) => (name === 'today' ? today : name);
  const daysOf = (query: EventsQuery) => {
    const { days } = filtersFromQuery(query, today);
    return days === 'all' ? 'all' : days.map((day) => (day === today ? 'today' : day)).join();
  };
  it.each(shared.days)('$name', ({ before, steps, looksAt, after }) => {
    let query: EventsQuery = before === 'today' ? {} : { days: before === 'all' ? 'all' : [before] };
    for (const step of steps) {
      const filters = filtersFromQuery(query, today);
      if (step === 'search') query = withSearch(query, { kind: 'words', words: 'red van' });
      else if (step === 'class') query = queryFromFilters(toggleClass(filters, 'person'), today, null, query);
      else query = queryFromFilters({ ...filters, days: step === 'all' ? 'all' : [dayOf(step)] }, today, null, query);
      // Whatever is chosen comes back from the address as it was: a reload changes nothing.
      const { route } = { route: parseRoute(formatRoute({ screen: 'events', query })) };
      query = route.screen === 'events' ? route.query : {};
    }
    expect(daysOf(query)).toBe(looksAt);
    expect(daysOf(withSearch(query, null))).toBe(after);
  });
});

describe('the words on the screen', () => {
  it.each(shared.summary)('says “$says”', ({ words, total, classes, cameras, days, says }) => {
    expect(searchSummary(searchFor(words), total, classes, cameras, days)).toBe(says);
  });
  it.each(shared.nothing)('$title, $day', ({ words, classes, camera, cameras, day, title, detail }) => {
    expect(nothingFound(searchFor(words), classes, camera ?? (cameras ? `${cameras} cameras` : ''), day)).toEqual({ title, detail });
  });
  it.each(shared.note)('$name', ({ searchedFrom, from, says }) => {
    expect(stillFilling(searchedFrom === null ? null : us(searchedFrom), us(from), now, zone)).toBe(says);
  });
  it('has the clock’s one setting in it', () => {
    setTimeFormat('12h');
    expect(stillFilling(us('2026-12-27T13:05:00Z'), 0, now, zone)).toMatch(/^Events before 1:05.PM today/);
    setTimeFormat(null);
  });
  it.each(shared.rowDay)('puts $says under a result’s time', ({ at, says }) => {
    expect(resultDay(us(at), now, zone)).toBe(says);
  });
  it.each(shared.similar)('Find similar: $name', ({ picture, started, ended, off }) => {
    expect(similarOff({ snapshot: picture ? { id: 's', at_us: 0, widths: [320] } : null, start_us: us(started), end_us: ended ? now : null }, now)).toBe(off);
  });
  it.each(shared.words)('asks for “$asks”', ({ typed, asks }) => {
    expect(wordsAsked(typed)).toBe(asks);
  });
});

describe('the address', () => {
  it('keeps the words, whatever they are, and an event to be like', () => {
    const words = 'café & “red van”, 50% #1';
    const route = parseRoute(formatRoute({ screen: 'events', query: { q: words, cams: [CAM1] } }));
    expect(route).toMatchObject({ screen: 'events', query: { q: words, cams: [CAM1] } });
    expect(parseRoute('/events?like=abc-1&ev=abc-1')).toMatchObject({ query: { like: 'abc-1', ev: 'abc-1' } });
    expect(parseRoute('/events?q=%20%20')).toMatchObject({ query: {} });
  });
  it('is not given the filters of the last visit, and an event in it doesn’t change its days', () => {
    expect(isBareEventsQuery({ q: 'dog' })).toBe(false);
    expect(linkedEventDay({ q: 'dog', ev: 'a' }, { start_us: us('2026-12-20T12:00:00Z') }, zone, today)).toBeNull();
  });
});

describe('the results', () => {
  const item = (id: number, start: string, camera = CAM1): IncidentItem => ({ ...(page.items[0] as IncidentItem),
    id: `00000000-0000-4000-8000-${String(id).padStart(12, '0')}`, camera_id: camera, start_us: us(start), end_us: us(start) + 5_000_000, activity_start_us: us(start), activity_end_us: us(start) + 4_000_000 });
  const found = (items: IncidentItem[], extra: Partial<IncidentSearchPage> = {}) => ({ items, total: items.length, next_cursor: null, searched_from_us: null, ...extra });
  const askFor = (words: string, extra: Partial<SearchAsk> = {}): SearchAsk => ({ search: { kind: 'words', words }, filter: { kinds: ['object'] }, days: [today], startUs: 0, endUs: now, gaps: false, ...extra });
  const best = item(1, '2026-12-23T11:02:00Z'), near = item(2, '2026-12-23T11:02:20Z'), last = item(3, '2026-12-27T14:20:00Z', CAM2);
  function list() {
    const fetch = new FakeFetch<IncidentSearchQuery, IncidentSearchPage>('IncidentSearchPage'), clock = new FakeClock();
    let unavailable = 0;
    const made = new SearchList({ fetch: fetch.fetch, timeZone: () => zone, onUnavailable: () => { unavailable++; }, clock, pageRows: 2 });
    const answer = async (value: IncidentSearchPage) => {
      fetch.calls[fetch.calls.length - 1].resolve({ ok: true, value, headers: new Headers(), status: 200 });
      await new Promise((done) => setTimeout(done));
    };
    const refuse = async (status: number, code: 'expired' | 'not_searchable' | 'search_unavailable' | 'unavailable') => {
      fetch.calls[fetch.calls.length - 1].resolve({ ok: false, kind: 'api', code: code as never, error: { code, message: '' } as never, status });
      await new Promise((done) => setTimeout(done));
    };
    return { made, fetch, clock, answer, refuse, unavailable: () => unavailable };
  }
  const ids = (made: SearchList) => made.rows.map((row) => row.id);

  it('keep the server’s order, each event in a row of its own, under “Best match first”', async () => {
    const { made, answer } = list();
    made.setAsk(askFor('red van'));
    expect(made.loading).toBe(true);
    await answer(found([best, near, last]));
    expect(ids(made)).toEqual([best.id, near.id, last.id]);
    expect(made.sections.map((section) => section.label)).toEqual(['Best match first']);
    expect(made.total).toBe(3);
  });

  it('stay until the next answer is here, and an answer to words typed over is dropped', async () => {
    const { made, fetch, answer } = list();
    made.setAsk(askFor('red'));
    await answer(found([best]));
    made.setAsk(askFor('red van'));
    expect([ids(made), made.current, made.total]).toEqual([[best.id], false, null]);
    const old = fetch.calls[1];
    made.setAsk(askFor('red vans'));
    expect(old.signal.aborted).toBe(true);
    await answer(found([last]));
    expect([ids(made), made.current]).toEqual([[last.id], true]);
  });

  it('go on past the last row of a page, and are searched for again when the server has let go of them', async () => {
    const { made, fetch, answer, refuse } = list();
    made.setAsk(askFor('car'));
    await answer(found([best, near], { next_cursor: 'two', total: 3 }));
    let picked: string | null = null;
    expect(made.stepSelection('older', near.id, (row) => { picked = row.id; }).kind).toBe('load-more');
    expect(fetch.calls[1].query.cursor).toBe('two');
    await refuse(410, 'expired');
    expect(fetch.calls[2].query.cursor).toBeUndefined();
    await answer(found([best, near], { next_cursor: 'again', total: 3 }));
    expect(fetch.calls[3].query.cursor).toBe('again');
    await answer(found([last], { total: 3 }));
    expect(ids(made)).toEqual([best.id, near.id, last.id]);
  });

  it('stop when the server lets go of them again at once, and Try again goes on from there', async () => {
    const { made, fetch, answer, refuse } = list();
    // One of the two is on a day that wasn't chosen, so the list has one row.
    made.setAsk(askFor('car', { days: [today, '2026-12-22'], gaps: true }));
    await answer(found([last, best], { next_cursor: 'two' }));
    made.loadMore();
    await refuse(410, 'expired');
    await answer(found([last, best], { next_cursor: 'three' }));
    expect(fetch.calls[3].query.cursor).toBe('three');
    await refuse(410, 'expired');
    expect([fetch.calls.length, made.moreFailed, made.loadingMore, ids(made)]).toEqual([4, true, false, [last.id]]);
    made.retry();
    const other = item(4, '2026-12-27T15:00:00Z');
    await answer(found([other]));
    expect([ids(made), made.moreFailed]).toEqual([[last.id, other.id], false]);
  });

  it('are still on their way while the first pages hold nothing on the chosen days', async () => {
    const { made, answer } = list();
    const seen: boolean[] = [];
    made.setAsk(askFor('car', { days: [today, '2026-12-22'], gaps: true }));
    await answer(found([best], { next_cursor: 'two' }));
    made.subscribe(() => seen.push(made.waiting));
    expect([made.loading, made.waiting]).toEqual([false, true]);
    await answer(found([near]));
    expect([made.waiting, ids(made), seen[seen.length - 1]]).toEqual([false, [], false]);
  });

  it('↓ from the event Find similar was pressed on goes to the best match', async () => {
    const { made, answer } = list();
    made.setAsk(askFor('', { search: like }));
    await answer(found([best, near]));
    expect(made.stepSelection('older', 'an-event', () => {})).toMatchObject({ kind: 'pick', row: { id: best.id } });
  });

  it('leave out days between the chosen ones, and then give no count', async () => {
    const { made, answer } = list();
    made.setAsk(askFor('car', { days: [today, '2026-12-22'], gaps: true }));
    await answer(found([best, last]));
    expect([ids(made), made.total]).toEqual([[last.id], null]);
  });

  it('say what is wrong: an event not gone through yet, and a server that can’t search any more', async () => {
    const { made, refuse, unavailable, clock, fetch } = list();
    made.setAsk(askFor('', { search: like }));
    await refuse(409, 'not_searchable');
    expect(made.problem).toBe('not-yet');
    made.setAsk(askFor('car'));
    await refuse(503, 'search_unavailable');
    expect([made.problem, unavailable()]).toEqual(['failed', 1]);
    // A busy server is asked again by itself.
    made.retry();
    await refuse(503, 'unavailable');
    expect(made.loading).toBe(true);
    clock.advance(1_000);
    expect(fetch.calls).toHaveLength(4);
  });
});

describe('the search’s keys', () => {
  const press = (key: string, held: object = {}) => ({ key, ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, repeat: false, isComposing: false, ...held });
  it('/ and ⌘F go to the search field, and / typed in a field is a letter', () => {
    expect([opensSearch(press('/'), false), opensSearch(press('/', { shiftKey: true }), false), opensSearch(press('/'), true)]).toEqual([true, true, false]);
    expect([opensSearch(press('f', { metaKey: true }), true), opensSearch(press('f', { ctrlKey: true }), false), opensSearch(press('f'), false)]).toEqual([true, true, false]);
  });
  it('in the field Return searches, Esc clears and then leaves, and ↑ ↓ go through the results', () => {
    expect(searchFieldKey(press('Enter'), 'red van', false)).toBe('search');
    expect([searchFieldKey(press('Escape'), 'red van', false), searchFieldKey(press('Escape'), '', true), searchFieldKey(press('Escape'), '', false)]).toEqual(['clear', 'clear', 'leave']);
    expect([searchFieldKey(press('ArrowDown'), 'red', false), searchFieldKey(press('ArrowUp', { repeat: true }), 'red', false)]).toEqual(['older', 'newer']);
    expect([searchFieldKey(press('Backspace'), '', true), searchFieldKey(press('Backspace'), 'r', true)]).toEqual(['clear', null]);
    // Letters stay letters, and Enter that ends a composition isn't a search.
    expect([searchFieldKey(press('v'), '', false), searchFieldKey(press('Enter', { isComposing: true }), 'x', false)]).toEqual([null, null]);
  });
});

describe('Settings → Detection → Search', () => {
  const words = (state: string, extra: object = {}, on = true) => searchNow({ state, ...extra }, on, now, zone)?.words ?? null;
  it('says how it is doing', () => {
    expect(words('ready')).toBe('Ready');
    expect(words('downloading', { downloaded_percent: 62 })).toBe('Downloading 62%');
    expect(words('filling', { searched_from_us: us('2026-12-03T09:00:00Z') })).toBe('Going through older events: back to 3 December');
    expect(words('off')).toBe('Starting');
    expect(words('ready', {}, false)).toBeNull();
  });
});
