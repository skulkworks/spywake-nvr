// What Events says, the same in the apps: `shared-fixtures/events-words.json`, which the apps' tests read too.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { Health, IncidentItem, TrackClass } from '../src/lib/sw/api';
import { activeDurationText, buildEventRows, classParents, emptyFilterMessage, listFilterFor, newEventsText, noEventsMessage, type ListClass } from '../src/ui/events';
import { classChoices, detectionBanner, knownFilters, untitledTags } from '../src/ui/events/browser';
import { filterParams, matchesFilter, normalizeFilter } from '../src/ui/events/filter';
import { parseRoute, type EventsQuery } from '../src/ui/router';
import { incident } from './events-fakes';

type Title = { kind: string; classes: number[]; zones: string[]; with_person?: boolean; detector_ran?: boolean; says: string; chips: string[] };
type Shared = {
  classes: TrackClass[]; zones: Record<string, string>; titles: Title[];
  detection: { name: string; cameras: [string, string | null, string | null, string?][]; title: string | null; detail: string | null }[];
  noEvents: { motion: boolean; says: string }[];
  lengths: { seconds: number; says: string }[];
  newEvents: { count: number; says: string }[];
  ended: { says: string }[];
  slow: string;
  serverTimes: string;
  eventGone: string[];
  cameraGone: string;
  controls: { both: string[] };
  cameraEmpty: { camera: string; chosen: Chosen[]; when: string; says: string }[];
  cameraFilters: { chosen: Chosen[]; asks: { classes?: string; kinds?: string }; lists: string[] }[];
  links: { address: string; codes: number[]; words: string | null; like: string | null }[];
  cameraEvents: Record<string, { kind: string; classes: number[] }>;
};
type Chosen = 'people' | 'vehicles' | 'animals' | 'camera';
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/events-words.json', import.meta.url), 'utf8')) as Shared;
const zones = new Map(Object.entries(shared.zones).map(([id, name]) => [id, { name }]));

describe('an event’s title', () => {
  it.each(shared.titles)('$says', ({ kind, classes, zones: zone_ids, with_person, detector_ran, says, chips }) => {
    const item = { ...incident({}), kind, classes, zone_ids, with_person, detector_ran } as IncidentItem;
    const row = buildEventRows([item], { timeZone: 'UTC', classes: shared.classes, zones })[0];
    expect(row.headline).toBe(says);
    expect(untitledTags(row).map((tag) => tag.label)).toEqual(chips);
  });
});

describe('detection that isn’t running', () => {
  it.each(shared.detection)('$name', ({ cameras, title, detail }) => {
    const health = new Map(cameras.map(([name, state, model, on]) => [name, { analysis: state ? { state, model, ...(on ? { detector: { on } } : {}) } : null } as Pick<Health, 'analysis'>]));
    expect(detectionBanner(health, cameras.map(([name]) => ({ id: name, name })))).toEqual(title ? { title, detail } : null);
  });

  it.each(shared.noEvents)('an empty list, motion listed: $motion', ({ motion, says }) => {
    expect(noEventsMessage(motion ? 'listed' : 'faint')).toBe(says);
  });
});

const source = (file: string) => readFileSync(new URL(`../src/ui/${file}`, import.meta.url), 'utf8');

describe('the list', () => {
  it.each(shared.newEvents)('$says', ({ count, says }) => {
    expect(newEventsText(count)).toBe(`${says} ↑`);
  });

  it.each(shared.lengths)('an event that goes on has gone on for $says', ({ seconds, says }) => {
    expect(activeDurationText(0, seconds * 1_000_000)).toBe(says);
  });

  it('has the apps’ words, names and tooltips', () => {
    const screen = source('EventsScreen.svelte').replaceAll('${BROWSER_DAYS}', '30');
    for (const words of [...shared.ended.map((each) => each.says), shared.slow, shared.serverTimes, ...shared.eventGone, ...shared.controls.both]) expect(screen).toContain(words);
    expect(source('camera-screen.ts')).toContain(shared.cameraGone);
    expect(screen).not.toMatch(/ongoing|Older week/);
  });
});

describe('the chips over a camera’s own events', () => {
  const cls: Record<Chosen, ListClass> = { people: 'person', vehicles: 'vehicle', animals: 'animal', camera: 'camera' };
  const picked = (chosen: Chosen[]) => chosen.map((each) => cls[each]);

  it.each(shared.cameraFilters)('$chosen together', ({ chosen, asks, lists }) => {
    const filter = normalizeFilter(listFilterFor('cam', picked(chosen), 'faint', true));
    expect(filterParams(filter)).toMatchObject({ cameras: 'cam', ...asks });
    if (!asks.classes) expect(filterParams(filter).classes).toBeUndefined();
    const listed = Object.entries(shared.cameraEvents).filter(([name, event]) => name !== 'about'
      && matchesFilter({ ...incident({}), camera_id: 'cam', ...event } as IncidentItem, filter, classParents(shared.classes)));
    expect(listed.map(([name]) => name)).toEqual(lists);
  });

  it.each(shared.cameraEmpty)('$says', ({ camera, chosen, when, says }) => {
    expect(emptyFilterMessage(camera, picked(chosen), when === 'Today' ? 1 : 30)).toBe(says);
  });
});

describe('a link to Events', () => {
  it.each(shared.links)('$address', ({ address, codes, words, like }) => {
    const query = (parseRoute(address) as { query: EventsQuery }).query;
    expect([query.q ?? null, query.like ?? null]).toEqual([words, like]);
    const choices = classChoices(shared.classes, 'listed');
    const { classes } = knownFilters({ days: 'all', classes: query.classes ?? [], cams: [] }, choices, null);
    expect(classes.map((slug) => choices.get(slug)!.code).sort((a, b) => a - b)).toEqual(codes);
  });
});
