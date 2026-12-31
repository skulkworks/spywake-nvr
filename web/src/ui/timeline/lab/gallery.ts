/**
 * Every state the preview card can show, each with its worst-case content, for the lab's gallery (`gallery=1`) and the
 * measured check that every card has the same boxes. Invented events and clusters: nothing on the track
 * picks them yet, but the card already shows them, so they are built and measured here.
 */
import { buildPreviewCard, type PreviewCardData, type PreviewCardInput } from '../card';
import type { ClusterPill, TimelineEvent } from '../events';
import { localDateTimeToUtcUs } from '../timezone';
import { cameraEventLabel } from '../track-events';
import { HOUR_US, MIN_US, SEC_US } from '../units';

export interface GalleryEntry {
  readonly id: string;
  readonly title: string;
  readonly data: PreviewCardData;
}

const TZ = 'Europe/London';
const at = (month: number, day: number, hour: number, minute = 0, second = 0) =>
  localDateTimeToUtcUs({ year: 2026, month, day }, hour, minute, second, TZ);
/** Sunday 13 December 2026, 15:00, as the lab's normal day. */
const NOW = at(12, 13, 15);
const VIEW = { spanUs: HOUR_US, widthPx: 1000 };

/** The longest headline the card is asked to show: far longer than either size's label. */
export const LONGEST_HEADLINE =
  'Person carrying a large parcel walks up the porch steps, rings the bell twice, waits, then leaves it by the door';

/** Every title an event has on the track (track-events.ts), but for the names of species. */
export const EVENT_TITLES: ReadonlyArray<readonly [TimelineEvent['classes'][number], string]> = [
  ['person', 'Person'], ['vehicle', 'Vehicle'], ['vehicle', 'Motorcycle'], ['animal', 'Animal'], ['unknown', 'Unknown'], ['motion', 'Motion'],
  ['left_object', 'Left object'], ['left_object', 'Left object · with a person'], ['left_object', 'Object removed'],
  ...[null, 'person', 'vehicle', 'motion', 'line_crossing', 'intrusion'].map((kind) => ['camera', cameraEventLabel(kind)] as const),
];

const event = (startUs: number, classes: TimelineEvent['classes'], headline?: string, lengthUs = 98 * MIN_US + 20 * SEC_US): TimelineEvent => ({
  id: `ev-${startUs}`,
  startUs,
  endUs: startUs + lengthUs,
  classes,
  headline,
});

const cluster = (startUs: number, counts: ClusterPill['counts']): ClusterPill => {
  const count = counts.person + counts.vehicle + counts.animal + (counts.camera ?? 0);
  return {
    type: 'cluster',
    events: [],
    count,
    counts,
    segments: [],
    startUs,
    endUs: startUs + 47 * MIN_US,
    x1: 0,
    x2: 40,
    heightPx: 30,
  };
};

const base = { nowUs: NOW, timeZone: TZ, view: VIEW } as const;
const gap = (startUs: number, endUs: number, open = false) =>
  ({ kind: 'gap', startUs, endUs, openStart: open, openEnd: false }) as const;

const inputs: Array<{ id: string; title: string; input: PreviewCardInput }> = [
  { id: 'recorded', title: 'Recorded today: empty detail, empty icon slot', input: { ...base, timeUs: at(12, 13, 11, 43, 15), coverage: { kind: 'recorded' } } },
  {
    id: 'recorded-other-day',
    title: 'Recorded on another day, picture from another second',
    input: { ...base, timeUs: at(12, 9, 23, 58, 58), coverage: { kind: 'recorded' }, keyPictureTimeUs: at(12, 9, 23, 58, 51) },
  },
  {
    id: 'recorded-other-month',
    title: 'Recorded last month, picture from another second',
    input: { ...base, timeUs: at(11, 28, 22, 18, 48), coverage: { kind: 'recorded' }, keyPictureTimeUs: at(11, 28, 22, 18, 40) },
  },
  { id: 'sub-only', title: 'Sub stream only', input: { ...base, timeUs: at(12, 13, 13, 30), coverage: { kind: 'sub-only' } } },
  {
    id: 'sub-only-other-day',
    title: 'Sub stream only, yesterday, picture from another second',
    input: { ...base, timeUs: at(12, 12, 14, 10, 5), coverage: { kind: 'sub-only' }, keyPictureTimeUs: at(12, 12, 14, 9, 58) },
  },
  {
    id: 'event-drag',
    title: 'Inside an event while dragging: the longest headline, three classes',
    input: {
      ...base,
      timeUs: at(11, 30, 11, 43, 25),
      coverage: { kind: 'recorded' },
      event: event(at(11, 30, 11, 43, 15), ['person', 'vehicle', 'animal', 'motion'], LONGEST_HEADLINE),
      keyPictureTimeUs: at(11, 30, 11, 43, 12),
    },
  },
  {
    id: 'event-hover',
    title: 'An event hovered: the longest headline, three classes',
    input: {
      ...base,
      timeUs: at(12, 12, 9, 2),
      interaction: 'hover',
      coverage: { kind: 'recorded' },
      event: event(at(12, 12, 9, 1, 7), ['animal', 'person', 'vehicle'], LONGEST_HEADLINE),
    },
  },
  // One card for each kind of event, by the title it has on the track, whose words must fit whole.
  ...EVENT_TITLES.map(([cls, headline]) => ({
    id: `event-titled-${headline}`,
    title: `An event hovered, yesterday: ${headline}`,
    input: { ...base, timeUs: at(12, 12, 22, 58), interaction: 'hover' as const, coverage: { kind: 'recorded' } as const, event: event(at(12, 12, 22, 57, 48), [cls], headline, 59 * MIN_US + 48 * SEC_US) },
  })),
  {
    id: 'event-motion',
    title: 'Plain motion, no headline',
    input: { ...base, timeUs: at(12, 13, 10, 5), coverage: { kind: 'recorded' }, event: event(at(12, 13, 10, 4), ['motion'], undefined, 40 * SEC_US) },
  },
  {
    id: 'cluster',
    title: 'A cluster with every class',
    input: { ...base, timeUs: at(12, 10, 23, 2), interaction: 'hover', coverage: { kind: 'recorded' }, cluster: cluster(at(12, 10, 23, 2), { person: 128, vehicle: 47, animal: 23 }) },
  },
  {
    id: 'cluster-today',
    title: 'A cluster of one class, today',
    input: { ...base, timeUs: at(12, 13, 11, 2), interaction: 'hover', coverage: { kind: 'recorded' }, cluster: cluster(at(12, 13, 11, 2), { person: 4, vehicle: 0, animal: 0 }) },
  },
  {
    id: 'cluster-camera',
    title: 'A cluster of the camera’s own events',
    input: { ...base, timeUs: at(12, 13, 11, 2), interaction: 'hover', coverage: { kind: 'recorded' }, cluster: cluster(at(12, 13, 11, 2), { person: 0, vehicle: 0, animal: 0, camera: 12 }) },
  },
  { id: 'gap', title: 'A gap with its span', input: { ...base, timeUs: at(12, 13, 10, 0, 5), coverage: gap(at(12, 13, 9, 30), at(12, 13, 11, 44)) } },
  {
    id: 'gap-other-day',
    title: 'A gap on another day',
    input: { ...base, timeUs: at(11, 29, 12, 0), coverage: gap(at(11, 29, 3, 17), at(11, 30, 1, 3)) },
  },
  { id: 'gap-open', title: 'A gap open at an unloaded day: empty detail', input: { ...base, timeUs: at(12, 13, 0, 5), coverage: gap(at(12, 13, 0, 0), at(12, 13, 0, 10), true) } },
  { id: 'no-footage', title: 'Nothing recorded', input: { ...base, timeUs: at(12, 13, 14), coverage: { kind: 'no-footage' } } },
  { id: 'no-footage-other-day', title: 'Nothing recorded, another month', input: { ...base, timeUs: at(11, 25, 14), coverage: { kind: 'no-footage' } } },
  {
    id: 'before-oldest',
    title: 'Before the oldest footage, another month',
    input: { ...base, timeUs: at(11, 30, 23, 59), coverage: { kind: 'before-oldest', earliestUs: at(12, 1, 0) }, earliestUs: at(12, 1, 0) },
  },
  {
    id: 'before-oldest-today',
    title: 'Before the oldest footage, today',
    input: { ...base, timeUs: at(12, 13, 8, 50), coverage: { kind: 'before-oldest', earliestUs: at(12, 13, 9) }, earliestUs: at(12, 13, 9) },
  },
  { id: 'loading', title: 'A day loading', input: { ...base, timeUs: at(12, 11, 10), coverage: { kind: 'loading' } } },
  { id: 'loading-other-month', title: 'A day loading, another month', input: { ...base, timeUs: at(11, 23, 10), coverage: { kind: 'loading' } } },
  { id: 'live', title: 'The live edge, dragging', input: { ...base, timeUs: NOW - 30 * SEC_US, coverage: { kind: 'recorded' } } },
  { id: 'live-hover', title: 'The live edge, hovering', input: { ...base, timeUs: NOW - 30 * SEC_US, interaction: 'hover', coverage: { kind: 'recorded' } } },
  { id: 'future', title: 'The future, dragging', input: { ...base, timeUs: NOW + 5 * MIN_US, coverage: { kind: 'future' } } },
  { id: 'future-hover', title: 'The future, hovering: empty detail', input: { ...base, timeUs: NOW + 5 * MIN_US, interaction: 'hover', coverage: { kind: 'future' } } },
  { id: 'future-other-day', title: 'The future, tomorrow', input: { ...base, timeUs: at(12, 14, 0, 20), coverage: { kind: 'future' } } },
];

export const GALLERY: readonly GalleryEntry[] = inputs.map(({ id, title, input }) => ({ id, title, data: buildPreviewCard(input) }));
