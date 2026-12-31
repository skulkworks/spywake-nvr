import { coverageAtTime, coverageInRange, type CoverageHistory, type CoveragePointState } from './coverage';
import { formatLoadingDayLabel } from './days';
import {
  effectiveEventEndUs,
  MARK_CLASS_ORDER,
  type ClusterPill,
  type EventClass,
  type MarkEventClass,
  type TimelineEvent,
} from './events';
import { shouldSnapToLive } from './snap';
import { formatDayLabel, formatDuration, formatTime } from './timezone';
import { SEC_US } from './units';
import type { TimelineView } from './view';

export const MAX_CARD_CLASS_ICONS = 3;

export type CardDotKind =
  | 'none'
  | 'recorded'
  | 'sub'
  | 'live'
  | MarkEventClass
  | 'motion';

export type PreviewCardStateKind =
  | 'recorded'
  | 'sub-only'
  | 'event'
  | 'cluster'
  | 'gap'
  | 'no-footage'
  | 'before-oldest'
  | 'loading'
  | 'live'
  | 'future';

export type CardPictureState =
  | { readonly kind: 'frame'; readonly frameTimeUs: number }
  /**
   * A stored still over a gap: the still's own time, and the words on it ("Still · 11:43:10"); `stillUs` null
   * (and no words) while the first still for the gap is on its way, which leaves the slot blank.
   */
  | { readonly kind: 'still'; readonly stillUs: number | null; readonly text: string }
  | { readonly kind: 'loading' }
  | { readonly kind: 'message'; readonly text: string };

export type CardInteraction = 'drag' | 'hover';

export interface PreviewCardData {
  readonly state: PreviewCardStateKind;
  readonly stateDot: CardDotKind;
  readonly label: string;
  readonly timeText: string;
  readonly classIcons: readonly EventClass[];
  readonly detail: string;
  readonly picture: CardPictureState;
}

export interface PreviewCardInput {
  readonly timeUs: number;
  readonly nowUs: number;
  readonly timeZone: string;
  readonly view: Pick<TimelineView, 'spanUs' | 'widthPx'>;
  readonly coverage: CoveragePointState;
  readonly interaction?: CardInteraction;
  readonly cluster?: ClusterPill | null;
  readonly event?: TimelineEvent | null;
  readonly dayLoaded?: boolean;
  readonly earliestUs?: number | null;
  readonly keyPictureTimeUs?: number | null;
  /** The stored still for a card over a gap, when the screen shows stills; null or absent for none. */
  readonly still?: CardStill | null;
}

/**
 * The still the screen has for the card: the answer to its last ask. `forUs` is the card time it answers, and
 * `pictureUs` the still's own time (null: none near that time, inside its gap). An answer for another time is still on
 * its way for this one; its still is shown meanwhile, with its own time, when it lies in the same gap.
 */
export interface CardStill {
  readonly forUs: number | null;
  readonly pictureUs: number | null;
}

/** The card's words for a still: what it is and its own time. */
export function stillText(stillUs: number, timeZone: string): string {
  return `Still · ${formatTime(stillUs, timeZone, true)}`;
}

const CLASS_DISPLAY_LABEL: Readonly<Record<EventClass, string>> = {
  person: 'Person',
  vehicle: 'Vehicle',
  animal: 'Animal',
  camera: 'Camera event',
  left_object: 'Left object',
  unknown: 'Unknown',
  motion: 'Motion',
};

/** A pill of one class is named by it, as on the Mac. */
const CLASS_PLURAL: Readonly<Record<MarkEventClass, string>> = {
  person: 'People',
  vehicle: 'Vehicles',
  animal: 'Animals',
  left_object: 'Objects',
  camera: 'Camera events',
  unknown: 'Unknown',
};

function isDifferentSecond(aUs: number, bUs: number): boolean {
  return Math.floor(aUs / SEC_US) !== Math.floor(bUs / SEC_US);
}

/** An event's title as the card has room for it: the camera's icon says "(camera)", and opening it says who was there. */
function cardTitle(headline = ''): string {
  return headline.split(' · ')[0].replace(/ \(camera\)$/, '').trim();
}

function dedupeClasses(classes: readonly EventClass[]): EventClass[] {
  const out: EventClass[] = [];
  for (const cls of classes) {
    if (!out.includes(cls)) out.push(cls);
    if (out.length === MAX_CARD_CLASS_ICONS) break;
  }
  return out;
}

function withOtherDayPrefix(
  detail: string,
  timeUs: number,
  nowUs: number,
  timeZone: string,
): string {
  const dayLabel = formatDayLabel(timeUs, nowUs, timeZone);
  if (dayLabel === 'Today') return detail;
  return detail ? `${dayLabel} · ${detail}` : dayLabel;
}

/**
 * What a card over a gap shows of the still: the still's time; `pending` while the answer for this time is on its
 * way with no still of this gap to show meanwhile (the slot stays blank); `none` when there is no still near this time.
 */
function gapStill(still: CardStill, timeUs: number, gap: { readonly startUs: number; readonly endUs: number }): number | 'pending' | 'none' {
  const inGap = still.pictureUs !== null && still.pictureUs >= gap.startUs && still.pictureUs < gap.endUs;
  if (still.forUs === timeUs) return inGap ? (still.pictureUs as number) : 'none';
  return inGap ? (still.pictureUs as number) : 'pending';
}

/**
 * Produces the fixed-slot text/data content for the timeline preview card.
 * Sizes and layout boxes belong to the drawing package.
 */
export function buildPreviewCard(input: PreviewCardInput): PreviewCardData {
  const {
    timeUs,
    nowUs,
    timeZone,
    view,
    cluster,
    event,
    coverage,
    earliestUs = null,
    keyPictureTimeUs = null,
    still = null,
  } = input;
  const interaction: CardInteraction = input.interaction ?? 'drag';
  const dayLoaded = input.dayLoaded ?? true;

  // 1. Cluster pill (hover)
  if (cluster) {
    const presentClasses = MARK_CLASS_ORDER.filter((cls) => (cluster.counts[cls] ?? 0) > 0).slice(0, MAX_CARD_CLASS_ICONS);

    return {
      state: 'cluster',
      stateDot: presentClasses[0] ?? 'none',
      label: presentClasses.length === 1 ? CLASS_PLURAL[presentClasses[0]] : 'Events',
      timeText: formatTime(cluster.startUs, timeZone, true),
      classIcons: presentClasses,
      detail: `${cluster.count} events · click to zoom`,
      picture: { kind: 'frame', frameTimeUs: keyPictureTimeUs ?? cluster.startUs },
    };
  }

  // 2. Future
  if (timeUs > nowUs || coverage.kind === 'future') {
    const baseDetail = interaction === 'drag' ? 'Let go to go live' : '';
    return {
      state: 'future',
      stateDot: 'none',
      label: 'Later than now',
      timeText: formatTime(timeUs, timeZone, true),
      classIcons: [],
      detail: withOtherDayPrefix(baseDetail, timeUs, nowUs, timeZone),
      picture: { kind: 'message', text: 'Not yet' },
    };
  }

  // 3. Live edge (within the live snap distance, unless directly inspecting an event). Hovering, nothing is held to
  // let go of: a click there goes live (a tap within the live snap distance ends live), so the detail says that.
  if (!event && shouldSnapToLive(timeUs, nowUs, view.spanUs, view.widthPx)) {
    return {
      state: 'live',
      stateDot: 'live',
      label: 'Live',
      timeText: 'now',
      classIcons: [],
      detail: interaction === 'hover' ? 'Click to go live' : 'Let go to go live',
      picture: { kind: 'frame', frameTimeUs: nowUs },
    };
  }

  // 4. Camera with no footage at all
  if (coverage.kind === 'no-footage') {
    return {
      state: 'no-footage',
      stateDot: 'none',
      label: 'Nothing recorded',
      timeText: formatTime(timeUs, timeZone, true),
      classIcons: [],
      detail: withOtherDayPrefix('', timeUs, nowUs, timeZone),
      picture: { kind: 'message', text: 'Nothing recorded' },
    };
  }

  // 5. Before the oldest footage
  if (coverage.kind === 'before-oldest' || (earliestUs !== null && timeUs < earliestUs)) {
    return {
      state: 'before-oldest',
      stateDot: 'none',
      label: 'No recording',
      timeText: formatTime(timeUs, timeZone, true),
      classIcons: [],
      detail: withOtherDayPrefix('', timeUs, nowUs, timeZone),
      picture: { kind: 'message', text: 'Before the oldest recording' },
    };
  }

  // 6. Unloaded day
  if (!dayLoaded || coverage.kind === 'loading') {
    return {
      state: 'loading',
      stateDot: 'none',
      label: formatLoadingDayLabel(timeUs, nowUs, timeZone),
      timeText: formatTime(timeUs, timeZone, true),
      classIcons: [],
      detail: '',
      picture: { kind: 'loading' },
    };
  }

  // 7. Gap (no recording)
  if (coverage.kind === 'gap') {
    const isOpen = coverage.openStart || coverage.openEnd;
    const baseDetail =
      !isOpen && coverage.endUs > coverage.startUs
        ? `${formatTime(coverage.startUs, timeZone)}–${formatTime(coverage.endUs, timeZone)} · ${formatDuration(coverage.endUs - coverage.startUs)}`
        : '';
    const detail = withOtherDayPrefix(baseDetail, timeUs, nowUs, timeZone);
    const timeText = formatTime(timeUs, timeZone, true);
    const shown = still ? gapStill(still, timeUs, coverage) : 'none';
    if (shown === 'none') {
      return { state: 'gap', stateDot: 'none', label: 'No recording', timeText, classIcons: [], detail, picture: { kind: 'message', text: 'No recording' } };
    }
    if (shown === 'pending') {
      return { state: 'gap', stateDot: 'none', label: 'No recording', timeText, classIcons: [], detail, picture: { kind: 'still', stillUs: null, text: '' } };
    }
    return {
      state: 'gap',
      stateDot: 'none',
      label: 'No video',
      timeText,
      classIcons: [],
      detail,
      picture: { kind: 'still', stillUs: shown, text: stillText(shown, timeZone) },
    };
  }

  // 8. Event
  if (event) {
    const nonMotionClasses = dedupeClasses(event.classes.filter((c) => c !== 'motion'));
    const primaryClass: EventClass = nonMotionClasses[0] ?? 'motion';
    const classIcons: EventClass[] = nonMotionClasses.length > 0 ? nonMotionClasses : ['motion'];
    const effectiveEnd = effectiveEventEndUs(event, nowUs);
    const durationText = formatDuration(effectiveEnd - event.startUs);
    const displayTimeUs = interaction === 'hover' ? event.startUs : timeUs;
    const label = cardTitle(event.headline) || CLASS_DISPLAY_LABEL[primaryClass];

    // Without its day, as on the Mac: beside the icons there is no room for it.
    let detail: string;
    if (interaction === 'hover') {
      detail = `${durationText} · click to open`;
    } else if (keyPictureTimeUs !== null && isDifferentSecond(keyPictureTimeUs, timeUs)) {
      detail = `picture from ${formatTime(keyPictureTimeUs, timeZone, true)}`;
    } else {
      detail = durationText;
    }

    return {
      state: 'event',
      stateDot: primaryClass,
      label,
      timeText: formatTime(displayTimeUs, timeZone, true),
      classIcons,
      detail,
      picture: {
        kind: 'frame',
        frameTimeUs: keyPictureTimeUs ?? displayTimeUs,
      },
    };
  }

  // 9 & 10. Recorded footage (main) or Sub stream only (coverage is guaranteed recorded | sub-only here)
  const isSubOnly = coverage.kind === 'sub-only';
  const notes: string[] = isSubOnly ? ['Low quality'] : [];
  if (keyPictureTimeUs !== null && isDifferentSecond(keyPictureTimeUs, timeUs)) notes.push(`picture from ${formatTime(keyPictureTimeUs, timeZone, true)}`);

  return {
    state: isSubOnly ? 'sub-only' : 'recorded',
    stateDot: isSubOnly ? 'sub' : 'recorded',
    label: 'Recorded',
    timeText: formatTime(timeUs, timeZone, true),
    classIcons: [],
    detail: withOtherDayPrefix(notes.join(' · '), timeUs, nowUs, timeZone),
    picture: { kind: 'frame', frameTimeUs: keyPictureTimeUs ?? timeUs },
  };
}

export interface PreviewCardAtInput {
  /** The same prepared coverage the track draws, with the server's time zone it was prepared for. */
  readonly history: CoverageHistory;
  readonly timeUs: number;
  readonly nowUs: number;
  readonly view: Pick<TimelineView, 'spanUs' | 'widthPx'>;
  readonly interaction?: CardInteraction;
  readonly cluster?: ClusterPill | null;
  readonly event?: TimelineEvent | null;
  readonly keyPictureTimeUs?: number | null;
  readonly still?: CardStill | null;
}

/**
 * The card for a time on the track, worked out from the coverage history the track draws: what is recorded there, the
 * oldest footage, whether its day is loaded, all in the history's time zone. Only the stretches touching that time
 * are taken from the history, so it costs the same with a day or a fortnight loaded.
 */
export function previewCardAt(input: PreviewCardAtInput): PreviewCardData {
  const { history, timeUs, nowUs } = input;
  const prepared = coverageInRange(history, nowUs, timeUs, timeUs);
  return buildPreviewCard({
    timeUs,
    nowUs,
    timeZone: history.timeZone,
    view: input.view,
    coverage: coverageAtTime(prepared, timeUs),
    interaction: input.interaction,
    cluster: input.cluster,
    event: input.event,
    earliestUs: prepared.earliestUs,
    keyPictureTimeUs: input.keyPictureTimeUs,
    still: input.still,
  });
}
