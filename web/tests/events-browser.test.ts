import { describe, expect, it } from 'vitest';
import type { IncidentItem } from '../src/lib/sw/api';
import {
  checklistCameras,
  checklistQuery,
  barParts,
  browserIncidentFilter,
  BROWSER_DAYS,
  cameraCounts,
  camerasLabel,
  canPageWeek,
  checklistFilter,
  chooseAllDays,
  classChoices,
  classesWords,
  classSlug,
  detectionBanner,
  MOTION_CHIP,
  clearFilters,
  clickDay,
  dayClickFor,
  filterBadge,
  filtersFromQuery,
  linkedEventDay,
  firstDay,
  isBareEventsQuery,
  opensFresh,
  isDefaultFilters,
  knownFilters,
  knownRemembered,
  eventsPlainMotion,
  listPlainMotion,
  listDays,
  listIdentity,
  playerCamera,
  noMatchesMessage,
  pageWeek,
  shiftDay,
  queryFromFilters,
  filtersToKeep,
  rememberedFrom,
  sameRemembered,
  stepDay,
  stripDays,
  stripTiles,
  summaryText,
  toggleCamera,
  toggleClass,
  totalOf,
  untitledTags,
  weekFor,
  withRememberedFilters,
  type BrowserFilters,
} from '../src/ui/events/browser';
import { classParents, filterKey, filterParams, matchesFilter, narrowedByRemoval, normalizeFilter } from '../src/ui/events/filter';
import { formatRoute, parseRoute } from '../src/ui/router';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { CAM1, CAM2, CAM3, incident, INFO } from './events-fakes';

const ZONE = 'America/Boise';
const TODAY = '2026-12-15';
const NOW = localDateTimeToUtcUs({ year: 2026, month: 12, day: 15 }, 14, 30, 0, ZONE);
const CLASSES = [...INFO.classes, { code: 306, name: 'mountain lion', parent: 3 }, { code: 4, name: 'package', parent: null }];
const CHOICES = classChoices(CLASSES);
const PARENTS = classParents(CLASSES);
const NAMES = new Map([[CAM1, 'Front porch'], [CAM2, 'Orchard'], [CAM3, 'Barn']]);

const f = (days: BrowserFilters['days'], classes: string[] = [], cams: string[] = []): BrowserFilters => ({ days, classes, cams });

describe('the address and the filters', () => {
  it('reads no days as today, keeps days inside the 30, and drops future and older days', () => {
    expect(filtersFromQuery({}, TODAY)).toEqual(f([TODAY]));
    expect(filtersFromQuery({ days: 'all' }, TODAY).days).toBe('all');
    expect(filtersFromQuery({ days: ['2026-12-13', '2026-12-14', '2026-12-16', '2026-11-15', '2026-11-16'] }, TODAY).days)
      .toEqual(['2026-12-14', '2026-12-13', '2026-11-16']);
    expect(filtersFromQuery({ days: ['2026-12-16'] }, TODAY).days).toEqual([TODAY]);
    expect(firstDay(TODAY)).toBe('2026-11-16');
  });

  it('writes today alone as no days, so a bookmark of today stays today, and round-trips through the router', () => {
    expect(queryFromFilters(f([TODAY]), TODAY)).toEqual({});
    const filters = f(['2026-12-14', '2026-12-12'], ['animal', 'person'], [CAM2, CAM1]);
    const query = queryFromFilters(filters, TODAY, 'abc-1');
    const address = formatRoute({ screen: 'events', query });
    expect(address).toBe(`/events?days=2026-12-12,2026-12-14&classes=animal,person&cams=${[CAM1, CAM2].sort().join(',')}&ev=abc-1`);
    const back = parseRoute(address);
    expect(back.screen).toBe('events');
    if (back.screen !== 'events') return;
    expect(filtersFromQuery(back.query, TODAY)).toEqual({ days: ['2026-12-14', '2026-12-12'], classes: ['animal', 'person'], cams: [CAM1, CAM2].sort() });
    expect(back.query.ev).toBe('abc-1');
    expect(formatRoute({ screen: 'events', query: queryFromFilters(f('all'), TODAY) })).toBe('/events?days=all');
  });

  it('knows the default and clears back to it', () => {
    expect(isDefaultFilters(f([TODAY]), TODAY)).toBe(true);
    expect(isDefaultFilters(f('all'), TODAY)).toBe(false);
    expect(isDefaultFilters(f(['2026-12-14']), TODAY)).toBe(false);
    expect(isDefaultFilters(f([TODAY], ['person']), TODAY)).toBe(false);
    expect(isDefaultFilters(f([TODAY], [], [CAM1]), TODAY)).toBe(false);
    expect(clearFilters(TODAY)).toEqual(f([TODAY]));
  });

  it('lists the chosen days newest first, or all 30 for All', () => {
    expect(listDays(f(['2026-12-14', '2026-12-12']), TODAY)).toEqual(['2026-12-14', '2026-12-12']);
    const all = listDays(f('all'), TODAY);
    expect(all).toHaveLength(BROWSER_DAYS);
    expect(all[0]).toBe(TODAY);
    expect(all[29]).toBe('2026-11-16');
  });
});

describe('the class and camera filters kept between visits', () => {
  const kept = { classes: ['person', 'deer'], cams: [CAM2, CAM1] };

  it('open the screen when the address names no class, camera or event, sorted as the address writes them', () => {
    const opened = withRememberedFilters({}, kept);
    expect(opened).toEqual({ classes: ['deer', 'person'], cams: [CAM1, CAM2].sort() });
    expect(filtersFromQuery(opened, TODAY)).toEqual(f([TODAY], ['deer', 'person'], [CAM1, CAM2].sort()));
    expect(withRememberedFilters({}, { classes: ['animal'], cams: [] })).toEqual({ classes: ['animal'] });
    expect(withRememberedFilters({}, { classes: [], cams: [CAM3] })).toEqual({ cams: [CAM3] });
  });

  it('never bring the days back: the screen opens on today', () => {
    expect(filtersFromQuery(withRememberedFilters({}, kept), TODAY).days).toEqual([TODAY]);
  });

  it('apply to a bare /events only: an address that names days is a link or a reload of one, and is kept as it is', () => {
    for (const query of [{ days: 'all' as const }, { days: ['2026-12-14'] }, { days: ['2026-12-13', '2026-12-14'] }]) {
      expect(withRememberedFilters(query, kept)).toBe(query);
    }
  });

  it('leave an address alone that names a class, a camera or an event, so a link is never narrowed', () => {
    for (const query of [{ classes: ['animal'] }, { cams: [CAM3] }, { ev: 'abc-1' }, { days: 'all' as const, ev: 'abc-1' }]) {
      expect(withRememberedFilters(query, kept)).toBe(query);
    }
  });

  it('keep what a change chose and nothing for a change of days alone (a link’s own filters are never taken for the person’s)', () => {
    const link = f([TODAY], ['animal'], [CAM3]);
    // Only the day changes: nothing to keep.
    expect(filtersToKeep(link, f(['2026-12-14'], ['animal'], [CAM3]), false)).toBeNull();
    expect(filtersToKeep(link, f('all', ['animal'], [CAM3]), false)).toBeNull();
    expect(filtersToKeep(f([TODAY]), f(['2026-12-14']), false)).toBeNull();
    // A class or camera changes: the new choice is kept.
    expect(filtersToKeep(link, toggleClass(link, 'person'), false)).toEqual({ classes: ['animal', 'person'], cams: [CAM3] });
    expect(filtersToKeep(link, toggleCamera(link, CAM1), false)).toEqual({ classes: ['animal'], cams: [CAM1, CAM3].sort() });
    // Clear forgets, even from filters that were empty (an address that named an event only).
    expect(filtersToKeep(f([TODAY]), clearFilters(TODAY), true)).toEqual({ classes: [], cams: [] });
    expect(filtersToKeep(link, { ...clearFilters(TODAY), days: link.days }, true)).toEqual({ classes: [], cams: [] });
  });

  it('are cleaned against the classes the server has, judged from the remembered classes themselves, not from the address', () => {
    const rem = (classes: string[], cams: string[] = []) => ({ classes, cams });
    // A Motion choice is kept unless plain motion is known to be Hidden, whatever the setting says otherwise.
    expect(knownRemembered(rem(['motion']), CLASSES, 'faint', true, null)).toEqual(rem(['motion']));
    expect(knownRemembered(rem(['motion']), CLASSES, 'listed', true, null)).toEqual(rem(['motion']));
    expect(knownRemembered(rem(['motion']), CLASSES, 'hidden', true, null)).toEqual(rem([]));
    // Not told yet: the setting is not known, so only a Motion choice stays; a class the server has not is dropped
    // all the same, so it never reaches the address.
    expect(knownRemembered(rem(['motion']), CLASSES, 'faint', false, null)).toEqual(rem(['motion']));
    expect(knownRemembered(rem(['unicorn']), CLASSES, 'faint', false, null)).toEqual(rem([]));
    expect(knownRemembered(rem(['person', 'unicorn']), CLASSES, 'faint', false, null)).toEqual(rem(['person']));
    // A class the server does not have goes, with the others kept.
    expect(knownRemembered(rem(['mountain-lion', 'unicorn', 'person']), CLASSES, 'faint', true, null)).toEqual(rem(['mountain-lion', 'person']));
  });

  it('are cleaned against the cameras this person can play back, once the catalog is in', () => {
    const rem = { classes: [], cams: [CAM1, 'gone-cam'] };
    expect(knownRemembered(rem, CLASSES, 'faint', true, new Set([CAM1, CAM2]))).toEqual({ classes: [], cams: [CAM1] });
    expect(knownRemembered(rem, CLASSES, 'faint', true, null)).toEqual(rem);
    expect(knownRemembered(rem, CLASSES, 'faint', false, new Set([CAM2]))).toEqual({ classes: [], cams: [] });
  });

  it('tell a bare /events from an address with anything of its own', () => {
    expect(isBareEventsQuery({})).toBe(true);
    for (const query of [{ days: 'all' as const }, { days: ['2026-12-14'] }, { classes: ['animal'] }, { cams: [CAM1] }, { ev: 'abc-1' }]) {
      expect(isBareEventsQuery(query)).toBe(false);
    }
  });

  it('open fresh on a push or a page just opened by address, never on Back, Forward, a reload or a replace', () => {
    expect(opensFresh('push', undefined, null)).toBe(true);
    expect(opensFresh('push', 'reload', { swEventsPlace: {} })).toBe(true);
    expect(opensFresh(null, 'navigate', null)).toBe(true);
    expect(opensFresh(null, undefined, null)).toBe(true);
    expect(opensFresh('pop', 'navigate', null)).toBe(false);
    expect(opensFresh('replace', 'navigate', null)).toBe(false);
    expect(opensFresh(null, 'reload', null)).toBe(false);
    expect(opensFresh(null, 'back_forward', null)).toBe(false);
    // An entry that holds the list's place is the same list again, however the page came.
    expect(opensFresh(null, 'navigate', { swEventsPlace: { pages: 3 } })).toBe(false);
    expect(opensFresh(null, 'navigate', { other: 1 })).toBe(true);
  });

  it('count the return from signing in as the page’s own opening, judged as a page just loaded', () => {
    // A replace that is the arrival after sign-in: a page opened by address opens fresh, a reload still does not.
    expect(opensFresh('replace', 'navigate', null, true)).toBe(true);
    expect(opensFresh('replace', 'reload', null, true)).toBe(false);
    expect(opensFresh('replace', 'navigate', { swEventsPlace: {} }, true)).toBe(false);
    // Without the arrival a replace is nobody's opening; a push or a pop is the same with it.
    expect(opensFresh('replace', 'navigate', null, false)).toBe(false);
    expect(opensFresh('pop', 'navigate', null, true)).toBe(false);
    expect(opensFresh('push', 'reload', null, true)).toBe(true);
  });

  it('change nothing when nothing is kept', () => {
    const query = {};
    expect(withRememberedFilters(query, { classes: [], cams: [] })).toBe(query);
  });

  it('keep the classes and cameras of any filters, in the order the address writes them, and tell a change from none', () => {
    const chosen = rememberedFrom(f(['2026-12-14'], ['person', 'animal'], [CAM2, CAM1]));
    expect(chosen).toEqual({ classes: ['animal', 'person'], cams: [CAM1, CAM2].sort() });
    expect(rememberedFrom(clearFilters(TODAY))).toEqual({ classes: [], cams: [] });
    expect(sameRemembered(chosen, rememberedFrom(f([TODAY], ['animal', 'person'], [CAM1, CAM2])))).toBe(true);
    expect(sameRemembered(chosen, { classes: ['animal'], cams: chosen.cams })).toBe(false);
    expect(sameRemembered(chosen, { classes: chosen.classes, cams: [] })).toBe(false);
  });

  it('drop a camera that no longer exists or cannot be seen, and a class the server no longer has, as the address does', () => {
    const known = knownFilters(f([TODAY], ['person', 'unicorn'], [CAM1, 'gone-cam']), CHOICES, new Set([CAM1, CAM2]));
    expect(rememberedFrom(known)).toEqual({ classes: ['person'], cams: [CAM1] });
    // Until the catalog is in nothing is dropped, so a slow catalog never costs a kept camera.
    expect(knownFilters(f([TODAY], [], ['gone-cam']), CHOICES, null).cams).toEqual(['gone-cam']);
  });
});

describe('classes, with species under their parents', () => {
  it('names every class by a slug, the chips by their fixed codes', () => {
    expect(classSlug('Mountain lion')).toBe('mountain-lion');
    expect(classSlug('  Deer ')).toBe('deer');
    expect(CHOICES.get('person')).toMatchObject({ code: 1, top: 1 });
    expect(CHOICES.get('animal')).toMatchObject({ code: 3, top: 3 });
    expect(CHOICES.get('deer')).toMatchObject({ code: 305, top: 3, name: 'Deer' });
    expect(CHOICES.get('mountain-lion')).toMatchObject({ code: 306, top: 3 });
    expect(CHOICES.get('package')).toMatchObject({ code: 4, top: 4 });
    expect(CHOICES.has('unknown')).toBe(false);
  });

  it('drops slugs and cameras the server does not know', () => {
    const filters = f([TODAY], ['animal', 'unicorn'], [CAM1, 'gone']);
    expect(knownFilters(filters, CHOICES, null)).toEqual(f([TODAY], ['animal'], [CAM1, 'gone']));
    expect(knownFilters(filters, CHOICES, new Set([CAM1, CAM2]))).toEqual(f([TODAY], ['animal'], [CAM1]));
    const clean = f([TODAY], ['person']);
    expect(knownFilters(clean, CHOICES, new Set())).toBe(clean);
  });

  // Compound filters against fixture incidents, by the server's rules as the mirror applies them (matchesFilter).
  const U = (letter: string) => `00000000-0000-4000-8000-0000000000${letter.charCodeAt(0).toString(16)}`;
  const rows: IncidentItem[] = [
    incident({ id: U('a'), camera_id: CAM1, kind: 'object', classes: [1] }),
    incident({ id: U('b'), camera_id: CAM2, kind: 'object', classes: [305] }),
    incident({ id: U('c'), camera_id: CAM2, kind: 'object', classes: [2, 1] }),
    incident({ id: U('d'), camera_id: CAM3, kind: 'object', classes: [306] }),
    incident({ id: U('e'), camera_id: CAM1, kind: 'motion', classes: [] }),
    incident({ id: U('g'), camera_id: CAM3, kind: 'object', classes: [3] }),
    incident({ id: U('l'), camera_id: CAM1, kind: 'left_object', classes: [] }),
    incident({ id: U('r'), camera_id: CAM1, kind: 'object_removed', classes: [] }),
  ];
  const ids = (filters: BrowserFilters, motion: 'faint' | 'listed' = 'faint') => {
    const filter = normalizeFilter(browserIncidentFilter(filters, CHOICES, motion));
    return rows.filter((row) => matchesFilter(row, filter, PARENTS)).map((row) => String.fromCharCode(parseInt(row.id.slice(-2), 16)));
  };

  it.each([
    ['nothing chosen: object and left-object incidents', f([TODAY]), ['a', 'b', 'c', 'd', 'g', 'l', 'r']],
    ['animals: the parent finds its species and leaves out left objects', f([TODAY], ['animal']), ['b', 'd', 'g']],
    ['deer: a species finds only itself', f([TODAY], ['deer']), ['b']],
    ['people or animals', f([TODAY], ['animal', 'person']), ['a', 'b', 'c', 'd', 'g']],
    ['vehicles', f([TODAY], ['vehicle']), ['c']],
    ['one camera', f([TODAY], [], [CAM2]), ['b', 'c']],
    ['two cameras and people', f([TODAY], ['person'], [CAM1, CAM2]), ['a', 'c']],
    ['animals on the barn', f([TODAY], ['animal'], [CAM3]), ['d', 'g']],
    ['deer on the barn: none', f([TODAY], ['deer'], [CAM3]), []],
  ])('%s', (_name, filters, expected) => {
    expect(ids(filters)).toEqual(expected);
  });

  it('lists plain motion only when the setting lists it and no class narrows the list, alongside left objects', () => {
    expect(ids(f([TODAY]), 'listed')).toEqual(['a', 'b', 'c', 'd', 'e', 'g', 'l', 'r']);
    expect(ids(f([TODAY], ['person']), 'listed')).toEqual(['a', 'c']);
    expect(browserIncidentFilter(f([TODAY]), CHOICES)).toEqual({ kinds: ['camera', 'left_object', 'object', 'object_removed'] });
    expect(browserIncidentFilter(f([TODAY]), CHOICES, 'listed')).toEqual({ kinds: ['camera', 'left_object', 'motion', 'object', 'object_removed'] });
    expect(browserIncidentFilter(f([TODAY], ['deer', 'person'], [CAM1]), CHOICES)).toEqual({ cameras: [CAM1], classes: [305, 1], kinds: ['object'] });
    expect(checklistFilter({ cameras: [CAM1], classes: [3], kinds: ['object'] })).toEqual({ classes: [3], kinds: ['object'] });
  });

  it('offers the Motion chip only while plain motion is listed, and a link naming it loses it otherwise', () => {
    const listed = classChoices(CLASSES, 'listed');
    expect(CHOICES.has('motion')).toBe(false);
    expect(classChoices(CLASSES, 'hidden').has('motion')).toBe(false);
    expect(listed.get('motion')).toMatchObject({ slug: 'motion', name: 'Motion' });
    expect(knownFilters(f([TODAY], ['motion']), CHOICES, null)).toEqual(f([TODAY]));
    expect(knownFilters(f([TODAY], ['motion']), listed, null)).toEqual(f([TODAY], ['motion']));
    // A class /info names "Motion" never takes the chip's slug.
    expect(classChoices([...CLASSES, { code: 9, name: 'Motion', parent: null }], 'faint').has('motion')).toBe(false);
  });

  it('keeps a Motion link until the setting is known, then drops it only under Hidden', () => {
    const motion = f([TODAY], ['motion']);
    // Not known yet: the link is taken as made on a Listed server, so the chip is offered and the filters are kept as asked.
    for (const setting of ['faint', 'listed', 'hidden'] as const) {
      const working = listPlainMotion(setting, false, motion);
      expect(working).toBe('listed');
      expect(eventsPlainMotion(setting, false, motion)).toBe('listed');
      expect(knownFilters(motion, classChoices(CLASSES, working), null)).toBe(motion);
    }
    // Other links are read with the setting as it stands.
    expect(listPlainMotion('faint', false, f([TODAY], ['person']))).toBe('faint');
    expect(listPlainMotion('hidden', false, f([TODAY]))).toBe('hidden');
    // Known: under Listed and Faint the slug stays, the Motion chip is offered (and on), and the list asks for plain
    // motion alone; Faint keeps motion out of the ordinary list only.
    for (const setting of ['listed', 'faint'] as const) {
      const working = listPlainMotion(setting, true, motion);
      const choices = classChoices(CLASSES, working);
      expect(choices.has('motion')).toBe(true);
      expect(knownFilters(motion, choices, null)).toBe(motion);
      expect(browserIncidentFilter(motion, choices, working)).toEqual({ kinds: ['motion'] });
    }
    // Under Faint, once the chip is off the list is the ordinary one again: objects and left objects, with no Motion chip.
    expect(listPlainMotion('faint', true, f([TODAY]))).toBe('faint');
    expect(classChoices(CLASSES, listPlainMotion('faint', true, f([TODAY]))).has('motion')).toBe(false);
    expect(browserIncidentFilter(f([TODAY]), CHOICES, listPlainMotion('faint', true, f([TODAY])))).toEqual({ kinds: ['camera', 'left_object', 'object', 'object_removed'] });
    // Hidden drops it.
    expect(knownFilters(motion, classChoices(CLASSES, listPlainMotion('hidden', true, motion)), null)).toEqual(f([TODAY]));
    // The rest of the screen (the banner, the notes, the player) keeps the server's setting.
    expect(eventsPlainMotion('faint', true, motion)).toBe('faint');
  });

  it('puts a link naming Motion and classes in canonical form: the classes stay, since the chips take turns', () => {
    const listed = classChoices(CLASSES, 'listed');
    const mixed = f([TODAY], ['motion', 'person']);
    expect(eventsPlainMotion('listed', false, mixed)).toBe('listed');
    expect(knownFilters(mixed, listed, null)).toEqual(f([TODAY], ['person']));
    expect(knownFilters(f([TODAY], ['animal', 'deer', 'motion']), listed, null)).toEqual(f([TODAY], ['animal', 'deer']));
    expect(knownFilters(mixed, CHOICES, null)).toEqual(f([TODAY], ['person']));
    // Motion and a slug the server has no class for: Motion alone is left.
    expect(knownFilters(f([TODAY], ['gone', 'motion']), listed, null)).toEqual(f([TODAY], ['motion']));
  });

  it('the Motion chip adds motion-only to the kind filter', () => {
    const listed = classChoices(CLASSES, 'listed');
    const motionIds = (filters: BrowserFilters) => {
      const filter = normalizeFilter(browserIncidentFilter(filters, listed, 'listed'));
      return rows.filter((row) => matchesFilter(row, filter, PARENTS)).map((row) => String.fromCharCode(parseInt(row.id.slice(-2), 16)));
    };
    expect(browserIncidentFilter(f([TODAY], ['motion'], [CAM1]), listed, 'listed')).toEqual({ cameras: [CAM1], kinds: ['motion'] });
    expect(motionIds(f([TODAY], ['motion']))).toEqual(['e']);
    expect(motionIds(f([TODAY]))).toEqual(['a', 'b', 'c', 'd', 'e', 'g', 'l', 'r']);
    // Not listed (a stale address the page has not cleaned yet): the chip means nothing and the list stays object and left-object.
    expect(browserIncidentFilter(f([TODAY], ['motion']), CHOICES, 'faint')).toEqual({ kinds: ['camera', 'left_object', 'object', 'object_removed'] });
    expect(browserIncidentFilter(f([TODAY], ['motion']), CHOICES, 'hidden')).toEqual({ kinds: ['camera', 'left_object', 'object', 'object_removed'] });
  });

  it('the Motion chip and the class chips take turns', () => {
    const motion = toggleClass(f([TODAY], ['animal', 'person']), MOTION_CHIP.slug);
    expect(motion.classes).toEqual(['motion']);
    expect(toggleClass(motion, 'deer').classes).toEqual(['deer']);
    expect(toggleClass(motion, 'motion').classes).toEqual([]);
  });

  it('says what the Motion chip lists, and that motion is listed when nothing is chosen', () => {
    const listed = classChoices(CLASSES, 'listed');
    expect(classesWords([], listed)).toBe('people, vehicles, animals and motion');
    expect(classesWords([], CHOICES)).toBe('people, vehicles and animals');
    expect(classesWords(['motion'], listed)).toBe('plain motion');
    expect(noMatchesMessage(f([TODAY], ['motion'], [CAM2]), listed, NAMES, ZONE, NOW)).toBe('No plain motion on Orchard today.');
  });

  it('toggles classes and cameras, None meaning all', () => {
    let filters = toggleClass(f([TODAY]), 'person');
    filters = toggleClass(filters, 'animal');
    expect(filters.classes).toEqual(['animal', 'person']);
    expect(toggleClass(filters, 'person').classes).toEqual(['animal']);
    let cams = toggleCamera(f([TODAY]), CAM2);
    cams = toggleCamera(cams, CAM1);
    expect(cams.cams).toEqual([CAM1, CAM2].sort());
    expect(toggleCamera(cams, CAM1).cams).toEqual([CAM2]);
    expect(toggleCamera(cams, null).cams).toEqual([]);
  });
});

describe('day ranges', () => {
  it('a click chooses one day and anchors there; Shift-click a range from the anchor either way', () => {
    let state = clickDay(f([TODAY]), null, '2026-12-10', {});
    expect(state.filters.days).toEqual(['2026-12-10']);
    expect(state.anchor).toBe('2026-12-10');
    state = clickDay(state.filters, state.anchor, '2026-12-13', { shift: true });
    expect(state.filters.days).toEqual(['2026-12-13', '2026-12-12', '2026-12-11', '2026-12-10']);
    expect(state.anchor).toBe('2026-12-10');
    state = clickDay(state.filters, state.anchor, '2026-12-08', { shift: true });
    expect(state.filters.days).toEqual(['2026-12-10', '2026-12-09', '2026-12-08']);
  });

  it('⌘ or Ctrl-click adds and takes away single days, never the last one', () => {
    let state = clickDay(f([TODAY]), TODAY, '2026-12-11', { toggle: true });
    expect(state.filters.days).toEqual([TODAY, '2026-12-11']);
    state = clickDay(state.filters, state.anchor, TODAY, { toggle: true });
    expect(state.filters.days).toEqual(['2026-12-11']);
    const again = clickDay(state.filters, state.anchor, '2026-12-11', { toggle: true });
    expect(again.filters.days).toEqual(['2026-12-11']);
  });

  it('from All, Shift and ⌘ start from the clicked day alone', () => {
    expect(clickDay(f('all'), TODAY, '2026-12-01', { shift: true }).filters.days).toEqual(['2026-12-01']);
    expect(clickDay(f('all'), TODAY, '2026-12-01', { toggle: true }).filters.days).toEqual(['2026-12-01']);
    expect(chooseAllDays(f([TODAY])).days).toBe('all');
  });

  it('the day menu gives a plain click what ⌘ does, or an end of a range, and a key held wins over the menu', () => {
    expect(dayClickFor('single', {})).toEqual({});
    expect(dayClickFor('separate', {})).toEqual({ toggle: true });
    expect(dayClickFor('range', {})).toEqual({ range: true });
    expect(dayClickFor('separate', { shift: true })).toEqual({ shift: true });
    expect(dayClickFor('range', { toggle: true })).toEqual({ toggle: true });
  });

  it('a date range is two clicks: the first starts it, the second ends it, a third starts the next', () => {
    const range = { range: true };
    let state = clickDay(f([TODAY]), null, '2026-12-10', range);
    expect(state.filters.days).toEqual(['2026-12-10']);
    state = clickDay(state.filters, state.anchor, '2026-12-12', range);
    expect(state.filters.days).toEqual(['2026-12-12', '2026-12-11', '2026-12-10']);
    state = clickDay(state.filters, state.anchor, '2026-12-08', range);
    expect(state.filters.days).toEqual(['2026-12-08']);
    state = clickDay(state.filters, state.anchor, '2026-12-07', range);
    expect(state.filters.days).toEqual(['2026-12-08', '2026-12-07']);
    state = clickDay(state.filters, state.anchor, '2026-12-10', range);
    state = clickDay(state.filters, state.anchor, '2026-12-10', range);
    expect(state.filters.days).toEqual(['2026-12-10']);
    state = clickDay(state.filters, state.anchor, '2026-12-12', range);
    expect(state.filters.days, 'the same day twice was a whole range').toEqual(['2026-12-12']);
    expect(clickDay(f('all'), null, '2026-12-01', range).filters.days).toEqual(['2026-12-01']);
  });

  it('Shift-click with no anchor ranges from the newest chosen day, and a day taken away is no anchor', () => {
    expect(clickDay(f(['2026-12-12']), null, '2026-12-14', { shift: true }).filters.days).toEqual(['2026-12-14', '2026-12-13', '2026-12-12']);
    expect(clickDay(f([TODAY, '2026-12-11']), TODAY, '2026-12-11', { toggle: true }).anchor).toBeNull();
  });

  it('← → move one day inside the 30; from several days or All they go to the newest chosen day', () => {
    expect(stepDay(f([TODAY]), -1, TODAY).days).toEqual(['2026-12-14']);
    expect(stepDay(f(['2026-12-14']), 1, TODAY).days).toEqual([TODAY]);
    expect(stepDay(f([TODAY]), 1, TODAY).days).toEqual([TODAY]);
    expect(stepDay(f(['2026-11-16']), -1, TODAY).days).toEqual(['2026-11-16']);
    expect(stepDay(f(['2026-12-12', '2026-12-10']), -1, TODAY).days).toEqual(['2026-12-12']);
    expect(stepDay(f('all'), -1, TODAY).days).toEqual([TODAY]);
  });
});

describe('the day strip', () => {
  it('pages by week, the newer arrow off on the current week, the older one off at the first day', () => {
    expect(stripDays(TODAY, TODAY, false)).toEqual(['2026-12-09', '2026-12-10', '2026-12-11', '2026-12-12', '2026-12-13', '2026-12-14', TODAY]);
    expect(canPageWeek(TODAY, 1, TODAY)).toBe(false);
    expect(canPageWeek(TODAY, -1, TODAY)).toBe(true);
    let end = TODAY;
    const ends: string[] = [];
    while (canPageWeek(end, -1, TODAY)) ends.push(end = pageWeek(end, -1, TODAY));
    expect(ends).toEqual(['2026-12-08', '2026-12-01', '2026-11-24', '2026-11-22']);
    expect(stripDays(end, TODAY, false)[0]).toBe(firstDay(TODAY));
    expect(pageWeek(end, 1, TODAY)).toBe('2026-11-29');
    // Left open for eight days on the oldest week, the arrow still goes a whole week on.
    const later = shiftDay(TODAY, 8);
    expect(canPageWeek(end, 1, later)).toBe(true);
    expect(pageWeek(end, 1, later)).toBe('2026-12-07');
    expect(stripDays(TODAY, TODAY, true)).toHaveLength(30);
  });

  it('stays on a week being picked from: any chosen day in view keeps it, so separate days and ranges can be taken from an older week', () => {
    expect(weekFor('2026-12-08', f([TODAY, '2026-12-05']), TODAY)).toBe('2026-12-08');
    expect(weekFor('2026-12-08', f([TODAY, '2026-11-20']), TODAY)).toBe(TODAY);
  });

  it('follows the selection to its week, and stays when the newest chosen day is already shown', () => {
    expect(weekFor(TODAY, f(['2026-12-12']), TODAY)).toBe(TODAY);
    expect(weekFor(TODAY, f(['2026-12-02']), TODAY)).toBe('2026-12-02');
    expect(weekFor(TODAY, f(['2026-11-17']), TODAY)).toBe('2026-11-22');
    expect(weekFor('2026-12-01', f('all'), TODAY)).toBe('2026-12-01');
  });

  const day = (count: number, byClass: Record<string, number>, byCamera: Record<string, number> = {}) => ({ count, by_class: byClass, by_camera: byCamera });

  it('labels tiles, scales bars to the busiest day in view and stacks them by class, sheens a day not loaded', () => {
    const counts = new Map([
      [TODAY, day(4, { 1: 2, 3: 2 })],
      ['2026-12-14', day(8, { 2: 8 })],
      ['2026-12-13', day(0, {})],
      ['2026-12-12', day(2, { 305: 1, 4: 1 })],
    ]);
    const filters = f(['2026-12-14', '2026-12-13', '2026-12-12', '2026-12-11']);
    const tiles = stripTiles(stripDays(TODAY, TODAY, false), filters, counts, TODAY, ZONE, NOW);
    const byKey = new Map(tiles.map((tile) => [tile.key, tile]));
    expect(byKey.get(TODAY)).toMatchObject({ weekday: 'Today', date: '15', label: 'Today', count: 4, pressed: false });
    expect(byKey.get(TODAY)!.bar).toEqual([{ cls: 'person', fraction: 0.25 }, { cls: 'animal', fraction: 0.25 }]);
    expect(byKey.get('2026-12-14')).toMatchObject({ weekday: 'Yest.', label: 'Yesterday', count: 8, pressed: true, between: false });
    expect(byKey.get('2026-12-14')!.bar).toEqual([{ cls: 'vehicle', fraction: 1 }]);
    expect(byKey.get('2026-12-13')).toMatchObject({ weekday: 'Sun', count: 0, bar: [], pressed: true, between: true });
    expect(byKey.get('2026-12-12')).toMatchObject({ weekday: 'Sat', pressed: true, between: true });
    expect(byKey.get('2026-12-12')!.bar).toEqual([{ cls: 'other', fraction: 0.25 }]);
    expect(byKey.get('2026-12-11')).toMatchObject({ count: null, pressed: true, between: false });
    expect(byKey.get('2026-12-09')).toMatchObject({ weekday: 'Wed', count: null, pressed: false });
  });

  it('shares an incident with two classes between its parts so the bar keeps the day’s height', () => {
    expect(barParts(day(2, { 1: 2, 2: 2 }), 4)).toEqual([{ cls: 'person', fraction: 0.25 }, { cls: 'vehicle', fraction: 0.25 }]);
    expect(barParts(day(3, {}), 3)).toEqual([{ cls: 'other', fraction: 1 }]);
    expect(barParts(undefined, 3)).toEqual([]);
  });

  it('totals the chosen days and counts per camera only once every day is in', () => {
    const counts = new Map([
      [TODAY, day(4, {}, { [CAM1]: 3, [CAM2]: 1 })],
      ['2026-12-14', day(2, {}, { [CAM2]: 2 })],
    ]);
    expect(totalOf([TODAY, '2026-12-14'], counts)).toBe(6);
    expect(totalOf([TODAY, '2026-12-13'], counts)).toBeNull();
    expect(cameraCounts([TODAY, '2026-12-14'], counts)).toEqual(new Map([[CAM1, 3], [CAM2, 3]]));
    expect(cameraCounts(['2026-12-13'], counts)).toBeNull();
  });
});

describe('the Other chip', () => {
  it('asks for what the detector had no class for, on its own or with the other classes', () => {
    expect(browserIncidentFilter(f([TODAY], ['other']), CHOICES)).toEqual({ classes: [0], kinds: ['object'] });
    expect(browserIncidentFilter(f([TODAY], ['other', 'person']), CHOICES).classes).toEqual([0, 1]);
    expect(knownFilters(f([TODAY], ['other']), CHOICES, null).classes).toEqual(['other']);
    expect(classesWords(['other'], CHOICES)).toBe('other things');
    expect(noMatchesMessage(f([TODAY], ['other']), CHOICES, new Map(), ZONE, NOW)).toBe('No other things today.');
  });
});

describe('a row’s chips', () => {
  const person = { cls: 'person', label: 'Person' } as const;
  const deer = { cls: 'animal', label: 'Deer' } as const;
  it('name only the classes its title leaves out', () => {
    expect(untitledTags({ headline: 'Person', tags: [person] })).toEqual([]);
    expect(untitledTags({ headline: 'Person · Porch', tags: [person] })).toEqual([]);
    expect(untitledTags({ headline: 'Person · Deer park', tags: [person, deer] })).toEqual([deer]);
    expect(untitledTags({ headline: 'Left object · with a person · Porch', tags: [{ cls: 'left_object', label: 'Left object' }] })).toEqual([]);
    // One word that only starts another is not named by it.
    expect(untitledTags({ headline: 'Cattle', tags: [{ cls: 'animal', label: 'Cat' }] })).toHaveLength(1);
  });
});

describe('words', () => {
  it('summarises classes, cameras and days', () => {
    expect(summaryText(260, f(['2026-12-15', '2026-12-14', '2026-12-13'], ['animal']), CHOICES, NAMES, ZONE, NOW)).toBe('260 · animals · All cameras · 3 days');
    expect(summaryText(null, f([TODAY]), CHOICES, NAMES, ZONE, NOW)).toBe('people, vehicles and animals · All cameras · Today');
    expect(summaryText(3, f('all', ['deer', 'person'], [CAM2]), CHOICES, NAMES, ZONE, NOW)).toBe('3 · deer or people · Orchard · 30 days');
    expect(summaryText(1, f(['2026-12-07'], [], [CAM1, CAM3]), CHOICES, NAMES, ZONE, NOW)).toBe('1 · people, vehicles and animals · 2 cameras · Mon 7 Dec');
    expect(classesWords(['animal', 'person', 'vehicle'], CHOICES)).toBe('animals, people or vehicles');
    expect(camerasLabel([], NAMES)).toBe('All cameras');
    expect(filterBadge(f([TODAY], ['person'], [CAM1, CAM2]))).toBe(3);
  });

  it('says what did not match', () => {
    expect(noMatchesMessage(f([TODAY], ['vehicle'], [CAM2]), CHOICES, NAMES, ZONE, NOW)).toBe('No vehicles on Orchard today.');
    expect(noMatchesMessage(f(['2026-12-14']), CHOICES, NAMES, ZONE, NOW)).toBe('No events yesterday.');
    expect(noMatchesMessage(f(['2026-12-07'], ['animal']), CHOICES, NAMES, ZONE, NOW)).toBe('No animals on Mon 7 Dec.');
    expect(noMatchesMessage(f('all', ['deer']), CHOICES, NAMES, ZONE, NOW)).toBe('No deer in the last 30 days.');
    expect(noMatchesMessage(f(['2026-12-14', '2026-12-13'], [], [CAM1, CAM3]), CHOICES, NAMES, ZONE, NOW)).toBe('No events on 2 cameras on those days.');
  });
});

describe('the cameras the checklist offers', () => {
  const catalog = [
    { id: CAM1, name: 'Porch', state: 'active' },
    { id: CAM2, name: 'Orchard', state: 'hidden' },
    { id: CAM3, name: 'Old shed', state: 'disabled' },
  ] as const;
  it('an admin: every camera, Active and Hidden ones first, the Disabled ones in their own group', () => {
    expect(checklistCameras(catalog, { role: 'admin', grants: [] })).toEqual({
      current: [{ id: CAM1, name: 'Porch' }, { id: CAM2, name: 'Orchard' }],
      disabled: [{ id: CAM3, name: 'Old shed' }],
    });
  });
  it('a viewer: only cameras granted playback, never live alone', () => {
    const grants = [
      { camera_id: CAM1, live: true, playback: false },
      { camera_id: CAM2, live: true, playback: true },
      { camera_id: CAM3, live: false, playback: true },
    ];
    expect(checklistCameras(catalog, { role: 'viewer', grants })).toEqual({
      current: [{ id: CAM2, name: 'Orchard' }],
      disabled: [{ id: CAM3, name: 'Old shed' }],
    });
  });
  it('nothing before the session is known', () => {
    expect(checklistCameras(catalog, null)).toEqual({ current: [], disabled: [] });
  });
});

describe('the events player’s camera', () => {
  it('plays a camera that is there, shows the note for a Disabled one, and nothing of one that left the catalog', () => {
    const disabled = new Set([CAM2]);
    const gone = new Set([CAM3]);
    expect(playerCamera(CAM1, disabled, gone)).toBe('playable');
    expect(playerCamera(CAM2, disabled, gone)).toBe('disabled');
    expect(playerCamera(CAM3, disabled, gone)).toBe('gone');
  });
});

describe('the all-cameras query when a camera leaves the catalog', () => {
  it('changes, naming the camera to leave out, without sending it', () => {
    const all = browserIncidentFilter(f('all'), CHOICES, 'faint');
    const after = browserIncidentFilter(f('all'), CHOICES, 'faint', new Set([CAM3]));
    expect(filterKey(after)).not.toBe(filterKey(all));
    expect(after.removed).toEqual([CAM3]);
    expect(filterParams(after)).toEqual(filterParams(all));
    // The list keeps its place: the same list, narrowed.
    expect(listIdentity(after, ['2026-12-14'])).toBe(listIdentity(all, ['2026-12-14']));
    expect(narrowedByRemoval(all, after)).toBe(true);
    expect(narrowedByRemoval(after, all)).toBe(false);
    expect(narrowedByRemoval(all, browserIncidentFilter(f('all', ['person']), CHOICES, 'faint', new Set([CAM3])))).toBe(false);
  });
});

describe('what the checklist counts', () => {
  const filter = { cameras: [CAM1], classes: [3], kinds: ['object'] } as const;
  it('every camera for the chosen days and classes while open', () => {
    expect(checklistQuery(true, filter, ['2026-12-15'])).toEqual({ filter: checklistFilter(filter), days: ['2026-12-15'] });
  });
  it('no day at all while closed, so nothing is asked for, a change on the mirror included', () => {
    expect(checklistQuery(false, filter, ['2026-12-15'])).toEqual({ filter: checklistFilter(filter), days: [] });
  });
});

describe('an event named in the address opens on its day', () => {
  const at = (date: string) => {
    const [year, month, day] = date.split('-').map(Number);
    return localDateTimeToUtcUs({ year, month, day }, 10, 0, 0, 'UTC');
  };
  const on = (date: string) => incident({ start_us: at(date), end_us: at(date) + 5_000_000 });

  it('chooses the incident\'s day when the address names no days', () => {
    expect(linkedEventDay({ ev: 'x' }, on('2026-12-10'), 'UTC', TODAY)).toBe('2026-12-10');
  });

  it('keeps today, days the address names, and days outside the window', () => {
    expect(linkedEventDay({ ev: 'x' }, on(TODAY), 'UTC', TODAY)).toBeNull();
    expect(linkedEventDay({ ev: 'x', days: ['2026-12-14'] }, on('2026-12-10'), 'UTC', TODAY)).toBeNull();
    expect(linkedEventDay({ ev: 'x', days: 'all' }, on('2026-12-10'), 'UTC', TODAY)).toBeNull();
    expect(linkedEventDay({ ev: 'x' }, on('2026-10-01'), 'UTC', TODAY)).toBeNull();
  });

  it('uses the server\'s day, not UTC\'s', () => {
    const start = localDateTimeToUtcUs({ year: 2026, month: 12, day: 12 }, 23, 30, 0, 'America/Boise');
    const lateEvening = incident({ start_us: start, end_us: start + 5_000_000 });
    expect(linkedEventDay({ ev: 'x' }, lateEvening, 'America/Boise', TODAY)).toBe('2026-12-12');
  });
});

describe('detection not running', () => {
  const cams = [{ id: CAM1, name: 'Front porch' }, { id: CAM2, name: 'Orchard' }, { id: CAM3, name: 'Barn' }];
  // The detector down: failed with no model, motion still watched. A camera's own fault: failed, its model named.
  const state = (s: string | null, model: string | null = s === 'failed' ? null : 'fake@1') =>
    ({ analysis: s === null ? null : { state: s, since_us: 0, runs_per_s: 0, dropped_writes: 0, model } });
  const own = () => state('failed', 'fake@1');

  it('says nothing while every analysed camera runs, and for cameras without analysis or paused by setting', () => {
    expect(detectionBanner(new Map(), cams)).toBeNull();
    expect(detectionBanner(new Map([[CAM1, state('running')], [CAM2, state(null)], [CAM3, state('paused')]]), cams)).toBeNull();
  });

  it('names the server only when the detector is down, and otherwise the failed cameras this person sees', () => {
    const down = new Map([[CAM1, state('failed')], [CAM2, state(null)], [CAM3, state('failed')]]);
    expect(detectionBanner(down, cams)?.title).toBe('Detection is paused on this server');
    expect(detectionBanner(new Map([[CAM1, own()], [CAM3, state('running')]]), cams)?.title).toBe('Detection isn’t running on Front porch');
    expect(detectionBanner(new Map([[CAM1, own()], [CAM2, own()], [CAM3, state('running')]]), cams)?.title)
      .toBe('Detection isn’t running on Front porch and Orchard');
    // Every camera this person sees failed on its own: named, never "this server".
    expect(detectionBanner(new Map([[CAM1, own()], [CAM2, state('running')], [CAM3, state('running')]]), cams.slice(0, 1))?.title)
      .toBe('Detection isn’t running on Front porch');
    // A camera this person may not play back is not counted.
    expect(detectionBanner(new Map([[CAM1, own()]]), cams.slice(1))).toBeNull();
    const many = [1, 2, 3, 4, 5].map((n) => ({ id: `c${n}`, name: `Cam ${n}` }));
    expect(detectionBanner(new Map(many.map((c) => [c.id, own()])), many)?.title).toBe('Detection isn’t running on Cam 1, Cam 2, Cam 3 and 2 more');
  });

  it('promises nothing about movement, since health never says motion is still watched', () => {
    // The detector down on every camera, and one of them (Barn) also unable to make its decoder: all failed with no
    // model, so nothing tells the two apart, and no camera is promised motion.
    const down = new Map([[CAM1, state('failed')], [CAM2, state('failed')], [CAM3, state('failed')]]);
    expect(detectionBanner(down, cams)).toEqual({
      title: 'Detection is paused on this server',
      detail: 'No new people, vehicles or animals are found until it runs again. Recorded footage still plays.',
    });
    // A camera's own failure: no word about movement either.
    const own1 = new Map([[CAM1, own()], [CAM3, state('running')]]);
    expect(detectionBanner(own1, cams)?.detail).toBe('Recorded footage still plays.');
  });

  it('includes camera in kinds when no class chip narrows the filter', () => {
    const listed = classChoices(CLASSES, 'listed');
    expect(browserIncidentFilter(f([TODAY]), CHOICES, 'faint')).toEqual({ kinds: ['camera', 'left_object', 'object', 'object_removed'] });
    expect(browserIncidentFilter(f([TODAY]), listed, 'listed')).toEqual({ kinds: ['camera', 'left_object', 'motion', 'object', 'object_removed'] });
    expect(browserIncidentFilter(f([TODAY], ['person']), CHOICES, 'faint')).toEqual({ classes: [1], kinds: ['object'] });
    expect(browserIncidentFilter(f([TODAY], ['motion']), listed, 'listed')).toEqual({ kinds: ['motion'] });
  });
});

