// Settings → Detection and a camera's Events group: the words and
// choices of each row, where a camera's value comes from, the Stills row's two keys, the detector's installed models,
// what the detector is doing now and the sidebar's attention from it. Plain TypeScript, tested without a browser.
import type { AnalysisHealth, AnalysisSettings, CameraAnalysis, CameraAnalysisValues, Compute, EffectiveAnalysis, Health, InstalledModel, TrackClass } from '../../lib/sw/api';
import { EVERY, RECORD, type AnalysisKey } from './analysis-writes';
import type { RowLine } from './lines';
import { NO_ATTENTION, type Attention } from './sections';
import { DETECTOR_PLACE } from './server-kind';
import { byCamera, detectedByWords } from './own-detection';
import { capital, namesText } from '../words';

// --- How often to look ------------------------------------------------------------------------------------------

/** Every schedule, with its words: the four plain choices first, then the others, which Advanced offers. */
const SCHEDULES: readonly { readonly value: string; readonly label: string; readonly plain: boolean }[] = [
  { value: 'gate', label: 'When something moves', plain: true },
  { value: 'steady-1', label: 'About once a second', plain: true },
  { value: 'steady-2', label: 'About twice a second', plain: true },
  { value: 'always-10', label: 'Always ten a second', plain: true },
  { value: 'gate-floor-1', label: 'When something moves, and once a second', plain: false },
  { value: 'steady-1-gate', label: 'About once a second, more when something moves', plain: false },
  { value: 'steady-2-gate', label: 'About twice a second, more when something moves', plain: false },
];

/** The choices the Events group's pop-up offers: the four plain ones, and the current value when it is another. */
export function scheduleChoices(current: string, all = false): { readonly value: string; readonly label: string }[] {
  const shown = SCHEDULES.filter((each) => all || each.plain || each.value === current);
  if (!SCHEDULES.some((each) => each.value === current)) shown.push({ value: current, label: current, plain: false });
  return shown;
}

export const scheduleWords = (schedule: string) => (SCHEDULES.find((each) => each.value === schedule)?.label ?? schedule);

// --- Stills -----------------------------------------------------------------------------------------------------

/** The cadences a person can choose: every 5, 10, 30 or 60 seconds, in microseconds. */
export const CADENCES = [5_000_000, 10_000_000, 30_000_000, 60_000_000] as const;

/**
 * About how large a still is: the planning figure from a measurement, where previews of 320×180 at quality 60
 * averaged 4.9 KB at night and 8.9 KB by day. An estimate, said as
 * one ("About"); the server doesn't report a still's size.
 */
const STILL_BYTES = 7_000;

/** "About 60 MB a day" at a cadence, for quiet hours (busy ones add a still every 2 s). */
export function stillsPerDay(everyUs: number): string {
  const bytes = (86_400_000_000 / everyUs) * STILL_BYTES;
  const mb = bytes / 1_000_000;
  return `About ${mb >= 20 ? Math.round(mb / 5) * 5 : Math.round(mb)} MB a day`;
}

export type StillsChoice = 'off' | number;

/** What the Stills pop-up shows: Off, or the cadence while stills are on. */
export function stillsChoice(values: Pick<CameraAnalysisValues, 'preview' | 'preview_every_us'>): StillsChoice {
  return values.preview ? values.preview_every_us ?? 10_000_000 : 'off';
}

export const stillsWords = (choice: StillsChoice) => (choice === 'off' ? 'Off' : `Every ${choice / 1_000_000} seconds`);

/**
 * The patch a Stills choice writes: every timed choice writes `preview: true` with its cadence, so a camera's
 * choice stands on its own (turning the defaults' stills off later doesn't turn it off); Off writes
 * only `preview: false`, so the cadence is kept for later.
 */
export function stillsPatch(to: StillsChoice): Partial<Record<'preview' | typeof EVERY, unknown>> {
  if (to === 'off') return { preview: false };
  return { preview: true, [EVERY]: to };
}

/**
 * The keys Use default on a camera's Stills row removes: both, as one change, whichever the camera holds as the page
 * sees it, so a change elsewhere to either is reviewed.
 */
export const STILLS_KEYS = ['preview', EVERY] as const;

// --- Starts a recording -----------------------------------------------------------------------------------------

/**
 * The class table `/info` gives (sw-geom's built-in table), for the words a row says where `/info`
 * isn't at hand (a conflict line, the list of a camera's own values). The picker uses `/info.classes` itself.
 */
export const BUILTIN_CLASSES: readonly TrackClass[] = [
  { code: 0, name: 'unknown', parent: null },
  { code: 1, name: 'person', parent: null },
  { code: 2, name: 'vehicle', parent: null },
  { code: 3, name: 'animal', parent: null },
  { code: 101, name: 'cyclist', parent: 1 },
  { code: 102, name: 'motorcyclist', parent: 1 },
  { code: 201, name: 'car', parent: 2 },
  { code: 202, name: 'bicycle', parent: 2 },
  { code: 203, name: 'motorcycle', parent: 2 },
  { code: 204, name: 'bus', parent: 2 },
  { code: 205, name: 'truck', parent: 2 },
  { code: 301, name: 'bird', parent: 3 },
  { code: 302, name: 'cat', parent: 3 },
  { code: 303, name: 'dog', parent: 3 },
  { code: 304, name: 'bear', parent: 3 },
  { code: 305, name: 'deer', parent: 3 },
  { code: 306, name: 'mountain lion', parent: 3 },
  { code: 307, name: 'bobcat', parent: 3 },
  { code: 308, name: 'coyote', parent: 3 },
];

const PLURALS: Readonly<Record<string, string>> = { person: 'people', deer: 'deer', mouse: 'mice', sheep: 'sheep', fish: 'fish' };
/** A class's name as a group of them ("people", "cats", "mountain lions"). */
const pluralName = (name: string) => PLURALS[name] ?? (/(s|x|ch|sh)$/.test(name) ? `${name}es` : `${name}s`);
const parentOf = (code: number, classes: readonly TrackClass[]) =>
  classes.find((each) => each.code === code)?.parent ?? (code >= 100 ? Math.floor(code / 100) : null);

/**
 * In `record_classes`, a top-level class with no kind of its own: `parent × 100` (300, Other animals), which no real
 * kind is. It records a detection labelled the class itself (a plain Animal: a horse, a sheep, a
 * cow with stock models) and none of its kinds.
 */
const noKind = (parent: number) => parent * 100;
const isNoKind = (code: number) => code >= 100 && code % 100 === 0;
const nameOf = (code: number, classes: readonly TrackClass[]) => {
  const known = classes.find((each) => each.code === code);
  if (known) return pluralName(known.name);
  const parent = isNoKind(code) ? classes.find((each) => each.code === code / 100) : undefined;
  return parent ? `other ${pluralName(parent.name)}` : `class ${code}`;
};

/** A class's parts in a list: its kinds and its no-kind code (empty for a class with no kinds). */
const partsOf = (parent: number, classes: readonly TrackClass[]) => {
  const kinds = kindsOf(parent, classes).map((each) => each.code);
  return kinds.length ? [...kinds, noKind(parent)] : [];
};

/**
 * The names of a list's codes in code order, a class's parts said as the class but those left out when most of them
 * are listed ("animals except cats").
 */
function recordNames(record: readonly number[], classes: readonly TrackClass[]): string[] {
  const codes = [...record].sort((a, b) => a - b);
  const entries: [number, string][] = [];
  const said = new Set<number>();
  for (const top of tops(classes)) {
    const parts = partsOf(top.code, classes);
    const missing = parts.filter((each) => !codes.includes(each));
    if (codes.includes(top.code) || !codes.includes(noKind(top.code)) || !missing.length || missing.length * 2 > parts.length) continue;
    entries.push([top.code, `${pluralName(top.name)} except ${namesText(missing.map((each) => nameOf(each, classes)))}`]);
    for (const each of parts) said.add(each);
  }
  for (const code of codes) if (!said.has(code)) entries.push([code, nameOf(code, classes)]);
  return entries.sort((a, b) => a[0] - b[0]).map(([, name]) => name);
}

/**
 * `record_classes` alone, in words: "anything recognised", "nothing recognised", "people and vehicles", "only cats",
 * "people, vehicles and animals except cats".
 */
export function recordClassWords(record: readonly number[] | null | undefined, classes: readonly TrackClass[] = BUILTIN_CLASSES): string {
  if (record === null || record === undefined) return 'anything recognised';
  if (!record.length) return 'nothing recognised';
  const names = recordNames(record, classes);
  return names.length === 1 ? `only ${names[0]}` : namesText(names);
}

/**
 * The Starts a recording row's words for what starts a recording, the classes and plain motion together: "Anything
 * recognised", "Anything recognised and plain motion", "People and vehicles", "Only cats", "Cats and plain motion",
 * "Nothing recognised", "Only plain motion".
 */
export function recordWords(record: readonly number[] | null | undefined, motion: boolean, classes: readonly TrackClass[] = BUILTIN_CLASSES): string {
  if (!motion) return capital(recordClassWords(record, classes));
  if (record === null || record === undefined) return 'Anything recognised and plain motion';
  if (!record.length) return 'Only plain motion';
  return capital(namesText([...recordNames(record, classes), 'plain motion']));
}

/** One chip of the Starts a recording picker. `covered`: shown chosen because what covers it is chosen. */
type RecordChip = { readonly key: string; readonly label: string; readonly pressed: boolean; readonly covered: boolean };

/**
 * The picker's chips: Anything recognised, each top-level class, each class's kinds with its Other chip (`noKind`), and
 * Plain motion.
 */
type RecordChips = {
  readonly any: RecordChip;
  readonly classes: readonly RecordChip[];
  readonly kinds: readonly { readonly parent: RecordChip; readonly chips: readonly RecordChip[] }[];
  readonly motion: RecordChip;
};

/** The classes a person picks from (`/info.classes` without unknown). */
const pickable = (classes: readonly TrackClass[]) => classes.filter((each) => each.code !== 0);
const tops = (classes: readonly TrackClass[]) => pickable(classes).filter((each) => each.parent === null || each.parent === undefined);
const kindsOf = (parent: number, classes: readonly TrackClass[]) => pickable(classes).filter((each) => each.parent === parent);

/**
 * The chips for `record` and `motion`. Anything recognised (null) shows every class chosen, as covered by it; a chosen
 * top-level class shows its kinds and its Other chip chosen, as covered by it.
 */
export function recordChips(record: readonly number[] | null | undefined, motion: boolean, classes: readonly TrackClass[]): RecordChips {
  const any = record === null || record === undefined;
  const list = record ?? [];
  const chip = (code: number, label: string): RecordChip => {
    const parent = parentOf(code, classes);
    const covered = any || (parent !== null && list.includes(parent));
    return { key: String(code), label, pressed: covered || list.includes(code), covered };
  };
  const classChips = tops(classes).map((each) => chip(each.code, capital(pluralName(each.name))));
  return {
    any: { key: 'any', label: 'Anything recognised', pressed: any, covered: false },
    classes: classChips,
    kinds: tops(classes)
      .map((top, index) => {
        const kinds = kindsOf(top.code, classes).map((each) => chip(each.code, capital(pluralName(each.name))));
        const other = chip(noKind(top.code), `Other ${pluralName(top.name)}`);
        return { parent: classChips[index], chips: kinds.length ? [...kinds, other] : [] };
      })
      .filter((group) => group.chips.length > 0),
    motion: { key: 'motion', label: 'Plain motion', pressed: motion, covered: false },
  };
}

/**
 * What pressing a chip writes. Anything recognised turns into nothing recognised and back; Plain
 * motion turns `motion_records` on and off. A class, a kind or a class's Other chip is added or taken away. Taking
 * away one that is only covered takes what covers it apart: Anything recognised becomes the other top-level classes
 * (and, for a kind, its class's other parts); a chosen class becomes its other parts, its kinds and its Other code, so
 * "every animal but cats" still records a plain Animal. Adding a class drops its parts, and a class's every part
 * chosen is the class; its named kinds alone stay a list of kinds. The list stays in code order.
 */
export function recordPress(record: readonly number[] | null | undefined, motion: boolean, key: string,
  classes: readonly TrackClass[]): Partial<Record<typeof RECORD | 'motion_records', unknown>> {
  if (key === 'motion') return { motion_records: !motion };
  const any = record === null || record === undefined;
  if (key === 'any') return { [RECORD]: any ? [] : null };
  const code = Number(key);
  const parent = parentOf(code, classes);
  let list = any ? tops(classes).map((each) => each.code) : [...record];
  if (parent !== null && list.includes(parent)) {
    // A covered part taken away: its class becomes its other parts, and the part goes too when the list also holds it.
    list = [...list.filter((each) => each !== parent && each !== code), ...partsOf(parent, classes).filter((each) => each !== code)];
  } else if (list.includes(code)) {
    list = list.filter((each) => each !== code);
  } else {
    list = [...list.filter((each) => parentOf(each, classes) !== code), code];
    const parts = parent === null ? [] : partsOf(parent, classes);
    if (parent !== null && parts.every((each) => list.includes(each))) list = [...list.filter((each) => !parts.includes(each)), parent];
  }
  return { [RECORD]: [...new Set(list)].sort((a, b) => a - b) };
}

/**
 * The keys of the Starts a recording row a press's `patch` doesn't write: its save depends on them as the picker showed
 * them, so a change made elsewhere to either key since is the row's conflict, never a save that quietly keeps it.
 */
export function recordDepends(patch: Readonly<Record<string, unknown>>): string[] {
  return [RECORD, 'motion_records'].filter((key) => !(key in patch));
}

/** What the Starts a recording row shows: `record_classes` (null for anything recognised) and `motion_records`. */
export type RecordValues = { readonly record: readonly number[] | null; readonly motion: boolean };

/** What a [`RecordEdit`] needs from its page. */
type RecordEditIo = {
  /** Saves a press's patch from the row's edit; settles with the save's outcome (the engine's, null if nothing was sent). */
  readonly save: (patch: Record<string, unknown>) => unknown;
  /** Begins the row's next edit, its baseline what the row shows now. */
  readonly begin: () => void;
  /** What the row shows now. */
  readonly shown: () => RecordValues;
  readonly classes: () => readonly TrackClass[];
  /** What the picker shows changed. */
  readonly changed?: () => void;
};

/**
 * The Starts a recording picker's edit. It holds what the person sees in the picker, from when it
 * opened, moved by their own presses, and computes each press from that. One press is out at a time, saved from the
 * edit begun before it (as the picker opened, or as the press before it settled), and each save depends on both of the
 * row's keys (`recordDepends`), so a change made elsewhere meanwhile is the row's conflict, never a press computed
 * from it. Presses made while one is out wait their turn, and apply from the new baseline once it is saved. A press
 * that isn't saved (a conflict, a refusal, no reply) stops the presses behind it: the row's line
 * says why (Review Changes, or the error with its action), the picker shows the server's values, and `stopped` is
 * set until the next press.
 */
export class RecordEdit {
  #held: RecordValues;
  #waiting: string[] = [];
  #running: Promise<void> | null = null;
  #closed = false;
  #stopped = false;

  constructor(private readonly io: RecordEditIo) {
    this.#held = io.shown();
  }

  /** What the picker shows. */
  get held(): RecordValues {
    return this.#held;
  }

  /** Whether the last press wasn't saved, so the presses behind it were stopped (the row's line says why). */
  get stopped(): boolean {
    return this.#stopped;
  }

  /** A chip pressed: saved now, or after the presses before it. */
  press(key: string): void {
    if (!this.#running) this.#stopped = false;
    this.#waiting.push(key);
    this.#running ??= this.#run().finally(() => { this.#running = null; });
  }

  /** The picker closed: presses still waiting are dropped, and no edit begins after the one out settles. */
  close(): void {
    this.#closed = true;
    this.#waiting = [];
  }

  /** Settles when every press made so far has. */
  async settled(): Promise<void> {
    while (this.#running) await this.#running;
  }

  async #run(): Promise<void> {
    for (let key = this.#waiting.shift(); key !== undefined; key = this.#waiting.shift()) {
      const held = this.#held;
      const patch = recordPress(held.record, held.motion, key, this.io.classes());
      this.#held = {
        record: RECORD in patch ? (patch[RECORD] as readonly number[] | null) : held.record,
        motion: 'motion_records' in patch ? (patch.motion_records as boolean) : held.motion,
      };
      this.io.changed?.();
      const outcome = await this.io.save(patch);
      if (this.#closed) return;
      if (!saved(outcome)) {
        this.#waiting = [];
        this.#stopped = true;
      }
      this.#held = this.io.shown();
      this.io.begin();
      this.io.changed?.();
    }
  }
}

/** Whether a save's outcome (the engine's `Outcome`, or null when nothing was sent) is a save. */
const saved = (outcome: unknown) => typeof outcome === 'object' && outcome !== null && (outcome as { kind?: unknown }).kind === 'saved';


// --- Sources ----------------------------------------------------------------------------------------------------

/** Where a row's value comes from on a camera's page: the defaults, the camera's own, or both (the Stills row). */
export type Source = { readonly kind: 'default' } | { readonly kind: 'own'; readonly keys: readonly string[] };

/** A row of `keys`: own when the camera holds any of them (Use default removes those it holds), otherwise default. */
export function sourceOf(view: Pick<EffectiveAnalysis, 'sources'>, keys: readonly string[]): Source {
  const own = keys.filter((key) => view.sources[key] === 'camera');
  return own.length ? { kind: 'own', keys: own } : { kind: 'default' };
}

/**
 * The Stills row's help when its two keys come from different places: which part is the camera's own and which
 * the default's ("Turned on for this camera; every 10 s from Defaults."). Null when both come from one place.
 */
export function stillsSourceLine(view: Pick<EffectiveAnalysis, 'sources' | 'values'>): string | null {
  const on = view.sources.preview === 'camera';
  const every = view.sources[EVERY] === 'camera';
  if (on === every || view.sources[EVERY] === undefined) return null;
  const seconds = `every ${(view.values.preview_every_us ?? 10_000_000) / 1_000_000} s`;
  const state = view.values.preview ? 'on' : 'off';
  if (on) return `Turned ${state} for this camera; ${seconds} from Defaults${view.values.preview ? '' : ' when on'}.`;
  return `${state === 'on' ? 'On' : 'Off'} from Defaults; ${seconds} for this camera${view.values.preview ? '' : ' when on'}.`;
}

// --- Words for values -------------------------------------------------------------------------------------------

/** The display aspects offered, besides the camera's own when it is another. Null on the defaults means 16:9. */
const ASPECTS = ['16:9', '4:3', '3:2', '1:1', '9:16'] as const;
export function aspectChoices(current: string): string[] {
  return (ASPECTS as readonly string[]).includes(current) ? [...ASPECTS] : [...ASPECTS, current];
}
export const aspectOf = (values: Pick<CameraAnalysisValues, 'display_aspect'>) => values.display_aspect ?? '16:9';
/** What the server takes for the proportions: W:H, each side a whole number from 1 to 64. */
export function aspectValid(text: string): boolean {
  const match = /^([1-9]\d*):([1-9]\d*)$/.exec(text);
  return !!match && Number(match[1]) <= 64 && Number(match[2]) <= 64;
}
export const ASPECT_RANGE = 'Use W:H, each side a whole number from 1 to 64.';

/** A threshold as a percentage, at the precision it has (0.725 is "72.5"). */
export const percentText = (fraction: number) => String(Number((fraction * 100).toFixed(2)));
/**
 * A percentage typed into a threshold: from `low` to `high` (50 to 100 for the duplicate thresholds) with up to two
 * decimals, kept exactly (72.55 is 0.7255), or null when it isn't one; more decimals are refused, never rounded.
 */
export function percentValue(text: string, low = 50, high = 100): number | null {
  if (!/^\d+(\.\d{1,2})?$/.test(text.trim())) return null;
  const value = Number(text);
  return value >= low && value <= high ? Number((value / 100).toFixed(4)) : null;
}
/** What a threshold row says when its percentage is out of range. */
export const percentRange = (low: number, high: number) => `Use a percentage from ${low} to ${high}, with up to two decimals.`;

/** The thresholds the Advanced rows take as percentages, with the range the server accepts for each (from, to). */
export const THRESHOLD_RANGE = {
  duplicate_iou: [50, 100],
  duplicate_contained: [50, 100],
  min_confidence: [10, 90],
  strong_confidence: [15, 95],
} as const satisfies Record<string, readonly [number, number]>;
export type Threshold = keyof typeof THRESHOLD_RANGE;
/** What the server uses for a confidence it has not been given (a server that predates it leaves it out of what it sends). */
const CONFIDENCE_DEFAULT = { min_confidence: 0.15, strong_confidence: 0.35 } as const;
/** A threshold's value in `values`, as a fraction. */
export const thresholdOf = (values: CameraAnalysisValues, key: Threshold): number =>
  key === 'min_confidence' || key === 'strong_confidence' ? values[key] ?? CONFIDENCE_DEFAULT[key] : values[key];

/** The close-up looks a camera may have in each look (0 is off), as the server accepts them. */
export const DETAIL_TILES = [0, 1, 2, 3, 4] as const;
/** The close-up looks in `values`: none on a server that predates them, which leaves them out of what it sends. */
export const detailTiles = (values: CameraAnalysisValues): number => values.detail_tiles ?? 0;
export const detailTilesLabel = (count: number): string => (count === 0 ? 'Off' : count === 1 ? '1 close-up' : `${count} close-ups`);

/**
 * A row's value in words, as its conflict line says it ("Changed on another device a moment ago, to …"). `full` names
 * what the plain words leave out: the cadence Stills keep while they are off.
 */
export function valueWords(key: AnalysisKey | 'stills' | 'records', values: CameraAnalysisValues, full = false): string {
  switch (key) {
    case 'records':
      return recordWords(values[RECORD], values.motion_records).toLowerCase();
    case RECORD:
      return recordClassWords(values[RECORD]);
    case 'schedule':
      return scheduleWords(values.schedule).toLowerCase();
    case 'stills':
    case 'preview':
    case EVERY: {
      const choice = stillsChoice(values);
      if (full && choice === 'off') return `off, every ${(values[EVERY] ?? 10_000_000) / 1_000_000} seconds when on`;
      return stillsWords(choice).toLowerCase();
    }
    case 'source':
      return values.source === 'main' ? 'the main stream' : 'the sub stream';
    case 'display_aspect':
      return aspectOf(values);
    case 'overlay_view':
      return values.overlay_view === 'same' ? 'the same place' : 'different places';
    case 'duplicate_iou':
    case 'duplicate_contained':
    case 'min_confidence':
    case 'strong_confidence':
      return `${percentText(thresholdOf(values, key))}%`;
    case 'detail_tiles':
      return detailTilesLabel(detailTiles(values)).toLowerCase();
    case 'detected_by':
      return detectedByWords(values);
    case 'enabled':
    case 'mask_overlays':
    case 'motion_records':
    case 'motion_notifies':
      return values[key] ? 'on' : 'off';
  }
}

/** The titles of the rows, for the list of a camera's own values and the Use Defaults sheet. */
export const ROW_TITLES: Readonly<Record<AnalysisKey, string>> = {
  enabled: 'Detect people, vehicles and animals',
  schedule: 'How often to look',
  preview: 'Stills',
  [EVERY]: 'Stills',
  [RECORD]: 'Starts a recording',
  motion_records: 'Plain motion starts a recording',
  motion_notifies: 'Plain motion sends notifications',
  source: 'Stream analysed',
  display_aspect: 'Picture proportions',
  mask_overlays: 'Ignore the camera’s clock and name',
  overlay_view: 'Clock and name on both streams',
  duplicate_iou: 'Overlapping boxes',
  duplicate_contained: 'A box inside another',
  min_confidence: 'Minimum confidence',
  strong_confidence: 'Confidence to start a box',
  detail_tiles: 'Look closer for small things',
  detected_by: 'Who detects',
};

/**
 * What a camera sets itself, in words, one entry per row ("How often to look: when something moves"), resolved on the
 * defaults so the Stills row reads as the camera has it. The two stills keys make one entry, and so do the
 * list and plain motion, said as the Starts a recording row says them
 * ("Starts a recording: cats and plain motion").
 */
export function ownWords(own: CameraAnalysis, defaults: CameraAnalysisValues): string[] {
  const values = { ...defaults, ...own } as CameraAnalysisValues;
  const words: string[] = [];
  let stills = false;
  let starts = false;
  for (const key of Object.keys(ROW_TITLES) as AnalysisKey[]) {
    if (!Object.hasOwn(own, key)) continue;
    if (key === 'preview' || key === EVERY) {
      if (stills) continue;
      stills = true;
      words.push(`Stills: ${valueWords('stills', values)}`);
      continue;
    }
    if (key === RECORD || key === 'motion_records') {
      if (starts) continue;
      starts = true;
      words.push(`${ROW_TITLES[RECORD]}: ${valueWords('records', values)}`);
      continue;
    }
    words.push(`${ROW_TITLES[key]}: ${valueWords(key, values)}`);
  }
  const others = unknownWords(unknownOverrides(own));
  if (others) words.push(others);
  return words;
}


/**
 * The Use Defaults sheet's list: each own value with the default it takes, the two stills keys as
 * one ("How often to look: When something moves → About once a second"). Keys this version doesn't know are named apart.
 */
export function resetWords(own: CameraAnalysis, defaults: CameraAnalysisValues): string[] {
  const from = { ...defaults, ...own } as CameraAnalysisValues;
  const words: string[] = [];
  let stills = false;
  for (const key of Object.keys(ROW_TITLES) as AnalysisKey[]) {
    if (!Object.hasOwn(own, key)) continue;
    const row = key === 'preview' || key === EVERY ? 'stills' : key;
    if (row === 'stills') {
      if (stills) continue;
      stills = true;
    }
    // Words that read the same but values that differ (Stills off on both sides, another cadence) are said in full.
    const plain = valueWords(row, from) === valueWords(row, defaults);
    words.push(`${ROW_TITLES[key]}: ${capital(valueWords(row, from, plain))} → ${capital(valueWords(row, defaults, plain))}`);
  }
  return words;
}

/** A camera's own values this version of the app doesn't know (a newer server's), by key. */
export function unknownOverrides(own: CameraAnalysis): string[] {
  return Object.keys(own).filter((key) => !Object.hasOwn(ROW_TITLES, key));
}

/** "1 setting this version of the app doesn't know: foo", or null when there are none. */
export function unknownWords(keys: readonly string[]): string | null {
  if (!keys.length) return null;
  return `${keys.length} ${keys.length === 1 ? 'setting' : 'settings'} this version of the app doesn’t know: ${keys.join(', ')}`;
}

// --- The detector -----------------------------------------------------------------------------------------------

/** A package's `detector.model` value. */
export const modelValue = (model: Pick<InstalledModel, 'name' | 'version'>) => `${model.name}@${model.version}`;

/**
 * The model a package is of, as people read it: "rf-detr-nano" of family "rf-detr" is "RF-DETR Nano", and so is
 * "rf-detr-nano-ane", its package for the Neural Engine.
 */
export function modelName(model: Pick<InstalledModel, 'name' | 'family' | 'model'>): string {
  const family = model.family.toLowerCase();
  const name = model.model ?? model.name;
  if (family && name.toLowerCase().startsWith(family + '-')) {
    const rest = name.slice(family.length + 1).split('-').map(capital);
    return [family.toUpperCase(), ...rest].join(' ');
  }
  return name;
}

/** "RF-DETR Nano · version 1 · Apache-2.0 licence". */
export const modelLine = (model: InstalledModel) => `${modelName(model)} · version ${model.version} · ${model.licence} licence`;

const order = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);
const byNameAndVersion = (a: Pick<InstalledModel, 'name' | 'version'>, b: Pick<InstalledModel, 'name' | 'version'>) =>
  order(a.name, b.name) || order(a.version, b.version);

/** The effective model as a key (`name@version`), the named one when it isn't installed, or null with none. */
export function effectiveModel(settings: Pick<AnalysisSettings, 'detector' | 'models'>, running: string | null = null): string | null {
  const chosen = chosenModel(settings, running);
  return chosen.model ? modelValue(chosen.model) : chosen.missing;
}

/** The package that runs now (`name@version`), as the cameras' health gives it, the same on every camera; null until one says. */
export const runningModel = (health: ReadonlyMap<string, Health>): string | null =>
  [...health.values()].find((each) => each.analysis?.model)?.analysis?.model ?? null;

/**
 * The package the detector uses: the one `detector.model` names, or when that is unset the one `running`, else the
 * first installed. Null when nothing is installed, or when the named one isn't installed (`missing` then holds its name).
 */
export function chosenModel(settings: Pick<AnalysisSettings, 'detector' | 'models'>, running: string | null = null): { readonly model: InstalledModel | null; readonly missing: string | null } {
  const models = settings.models ?? [];
  const named = settings.detector.model ?? null;
  // Unset: the server runs its catalogue's default, which only its health names. Until it does, the first installed
  // package in name and version order, compared as the server's strings are (`choose` in sw-server's analysis/models.rs),
  // whatever order the list comes in.
  if (named === null) {
    const runs = models.find((each) => modelValue(each) === running);
    return { model: runs ?? [...models].sort(byNameAndVersion)[0] ?? null, missing: null };
  }
  const model = models.find((each) => modelValue(each) === named) ?? null;
  return { model, missing: model ? null : named };
}

/** A package built for the Neural Engine, which goes by another name than its model. */
const forNeuralEngine = (model: InstalledModel) => !!model.model && model.model !== model.name;

/**
 * The Model menu: one line per model, whatever packages of it are installed. The server runs the newest that suits what
 * Runs on says. The line stands for the package in use, or else for the model's newest one, a Neural Engine package only
 * when there is no other. Packages from a server that doesn't name their model have a line each.
 */
export function modelChoices(settings: Pick<AnalysisSettings, 'detector' | 'models'>, running: string | null = null): InstalledModel[] {
  const inUse = effectiveModel(settings, running);
  const newest = (a: InstalledModel, b: InstalledModel) =>
    Number(forNeuralEngine(a)) - Number(forNeuralEngine(b)) || b.version.localeCompare(a.version, 'en', { numeric: true });
  const groups = new Map<string, InstalledModel[]>();
  for (const each of settings.models ?? []) {
    const key = each.model ?? modelValue(each);
    groups.set(key, [...(groups.get(key) ?? []), each]);
  }
  return [...groups.values()].map((group) => group.find((each) => modelValue(each) === inUse) ?? [...group].sort(newest)[0]);
}

export const COMPUTES: readonly { readonly value: Compute; readonly label: string }[] = [
  { value: 'ane', label: 'Neural Engine' },
  { value: 'gpu', label: 'GPU' },
];
/** What Runs on shows: `all`, which only older servers send, means the Neural Engine. */
export const computeOf = (settings: Pick<AnalysisSettings, 'detector'>): Compute => (settings.detector.compute === 'gpu' ? 'gpu' : 'ane');

/** What Runs on shows: the choice, or, from a server that finds out itself (`analysis.detector_place`), what it is. */
export type RunsOn = {
  readonly help: string;
  /** Whether there is a choice to make: Neural Engine or GPU. */
  readonly choice: boolean;
  /** What the detector runs on, by name; null with a choice, with nothing detected, and until the server has said. */
  readonly name: string | null;
  /** Why it isn't on a graphics card (quiet), or why nothing is detected (amber), in the server's words. */
  readonly line: RowLine | null;
};

/** Runs on from the server's capabilities and its cameras' health, where the answer is the same on every camera. */
export function runsOn(capabilities: readonly string[] | undefined, health: ReadonlyMap<string, Health>): RunsOn {
  if (!capabilities?.includes(DETECTOR_PLACE)) {
    return { help: 'Which part of the server’s Mac does the detecting.', choice: true, name: null, line: null };
  }
  // A camera that detects by itself says so of itself, which is nothing about the server's detector.
  const place = [...health.values()].map((each) => each.analysis?.detector).find((each) => each && each.on !== 'camera');
  return {
    help: 'The graphics card if the server can use it, otherwise the processor.',
    choice: false,
    name: place?.name ?? null,
    line: place?.reason ? { tone: place.on === 'none' ? 'slow' : 'info', text: place.reason } : null,
  };
}

// --- Now --------------------------------------------------------------------------------------------------------

/** What the detector is doing now, from the configuration and each camera's health (api.md Analysis v1 "Health"). */
export type DetectorNow = {
  /**
   * Running (green); Behind and Slowed down (amber); Unavailable (red: a model installed and detection on, but no analysis running);
   * Starting and Waiting (no dot); Not needed while every camera detects by itself; Off when detection is turned off on every camera; none with no package installed.
   */
  readonly state: 'running' | 'behind' | 'slowed' | 'unavailable' | 'starting' | 'waiting' | 'unneeded' | 'off' | 'none';
  readonly label: string;
  readonly words: string;
  /** Whatever the state, a newer version of the model didn't load, which the words say: the dot is amber, or red while Unavailable. */
  readonly warning?: true;
};

/** A camera as Now counts it: its name, its catalog state, its health, and whether detection is on for it (its effective `enabled`). */
type NowCamera = { readonly name: string; readonly state: string; readonly health: Health | undefined; readonly enabled?: boolean;
  /** The camera detects by itself, so the detector has nothing to do with it. */
  readonly own?: boolean };

type Analysed = { readonly name: string; readonly analysis: AnalysisHealth };

const names = (cameras: readonly { readonly name: string }[]) => namesText(cameras.map((camera) => camera.name));
const cameraCount = (count: number) => (count === 1 ? 'one camera' : `${count} cameras`);
const seconds = (us: number) => `${(us / 1_000_000).toFixed(us < 10_000_000 ? 1 : 0)} s`;

/**
 * The Now row. The configuration says what is off: cameras whose detection
 * is turned off and Disabled cameras aren't counted, and with none left Now is Off. `available` is whether the server
 * offers analysis (`analysis.v1`), or 'checking' while `/info` is read again: a model installed and detection on
 * without it, with no health that shows analysis, or a detector that failed, is Unavailable (red), which says why.
 * Otherwise Slowed down (amber: the detector can't keep up, so the server looks at every camera less often, at those with movement first), Behind (amber, with the delay the server gives), Running, Waiting for video, or Starting (a camera with no
 * analysis health yet, or one still `paused` after detection was turned on). `settings` name the model that can't keep
 * up and what it runs on. A newer version of the model that didn't load (health's `failed_update`) changes no state: it
 * adds its sentence, after the slowed-down one, for as long as health has it.
 */
export function detectorNow(cameras: readonly NowCamera[], installed: number, available: boolean | 'checking',
  settings: Pick<AnalysisSettings, 'detector' | 'models'> | null = null): DetectorNow {
  // Off is the configuration's: health such as a lingering `paused` never says it.
  const detecting = cameras.filter((camera) => camera.state !== 'disabled' && camera.enabled !== false);
  // A camera that detects by itself says how that goes on its own page; here it only is one less for the detector.
  const on = detecting.filter((camera) => !camera.own);
  const own = detecting.length - on.length;
  const themselves = own ? `${capital(cameraCount(own))} ${own === 1 ? 'detects by itself' : 'detect by themselves'}` : '';
  if (own && !on.length) return { state: 'unneeded', label: 'Not needed', words: own === 1 ? `${themselves}.` : 'Every camera detects by itself.' };
  if (installed === 0) return { state: 'none', label: 'Not installed', words: 'No detector is installed.' };
  if (!on.length) return { state: 'off', label: 'Off', words: cameras.length ? 'Detection is turned off on every camera.' : 'No cameras yet.' };
  // Health that shows analysis is fresher than a cached /info, and a check of /info under way isn't an outage.
  const analysing = on.some((camera) => camera.health?.analysis && camera.health.analysis.state !== 'failed');
  if (available === false && !analysing) return { state: 'unavailable', label: 'Unavailable', words: 'The detector isn’t running.' };
  const update = failedUpdateWords(on, settings);
  const said = (state: DetectorNow['state'], label: string, before: string, after: string): DetectorNow =>
    ({ state, label, words: [before, update, after].filter(Boolean).join(' '), ...(update ? { warning: true } : {}) });
  const analysed: Analysed[] = [];
  const starting: NowCamera[] = [];
  for (const camera of on) {
    const analysis = camera.health?.analysis;
    if (!analysis || analysis.state === 'starting' || analysis.state === 'paused') starting.push(camera);
    else analysed.push({ name: camera.name, analysis });
  }
  const failed = analysed.filter((camera) => camera.analysis.state === 'failed');
  if (failed.length) {
    const noDetector = failed.every((camera) => !camera.analysis.model);
    const where = failed.length === on.length ? (on.length === 1 ? '' : ' on every camera') : ` on ${names(failed)}`;
    return said('unavailable', 'Unavailable', noDetector ? `The detector isn’t running${where}.` : `The video of ${names(failed)} can’t be analysed.`, '');
  }
  const waiting = analysed.filter((camera) => camera.analysis.state === 'waiting');
  const looking = analysed.filter((camera) => camera.analysis.state !== 'waiting');
  const later = [
    ...(waiting.length ? [`${names(waiting)} waiting for video`] : []),
    ...(starting.length && (looking.length || waiting.length) ? [`${names(starting)} starting`] : []),
    ...(themselves ? [themselves.replace(/^O/, 'o')] : []),
  ];
  if (!looking.length) {
    if (waiting.length) return said('waiting', 'Waiting', '', later.join(' · '));
    return said('starting', 'Starting', '', [`Starting on ${cameraCount(starting.length)}`, ...later].join(' · '));
  }
  const looks = looking.reduce((sum, camera) => sum + camera.analysis.runs_per_s, 0);
  const delays = looking.map((camera) => camera.analysis.delay_p95_us).filter((delay): delay is number => typeof delay === 'number');
  const behind = looking.filter((camera) => camera.analysis.state === 'behind');
  // Looks a second to one place under ten ("about 2.5", "about 2", not "2.0"), and none said while it rounds to nothing.
  const rounded = looks < 10 ? Math.round(looks * 10) / 10 : Math.round(looks);
  const parts = [`On ${cameraCount(looking.length)}`];
  const slowed = looking.find((camera) => camera.analysis.slowed)?.analysis;
  if (slowed?.slowed) {
    // Rounded apart, so it never says 48 of the 48.
    parts.push(`about ${Math.floor(slowed.slowed.managed_per_s)} of the ${Math.ceil(slowed.slowed.wanted_per_s)} looks a second they need`);
  } else if (rounded > 0) parts.push(`about ${rounded} ${rounded === 1 ? 'look' : 'looks'} a second in all`);
  if (behind.length) {
    // Each camera behind with the delay the server gives, or plainly behind without one.
    const timed = behind.filter((camera) => typeof camera.analysis.delay_p95_us === 'number');
    const plain = behind.filter((camera) => typeof camera.analysis.delay_p95_us !== 'number');
    for (const camera of timed) parts.push(`${camera.name} is ${seconds(camera.analysis.delay_p95_us as number)} behind`);
    if (plain.length) parts.push(`${names(plain)} ${plain.length === 1 ? 'is' : 'are'} behind`);
  } else if (delays.length) {
    const most = Math.max(...delays);
    parts.push(most < 50_000 ? 'less than 0.1 s behind' : `at most ${seconds(most)} behind`);
  }
  parts.push(...later);
  if (slowed) return said('slowed', 'Slowed down', slowedWords(slowed, settings), parts.join(' · '));
  return said(behind.length ? 'behind' : 'running', behind.length ? 'Behind' : 'Running', '', parts.join(' · '));
}

/** That a newer version of the model didn't load and which one detection stays on; empty when none failed. */
function failedUpdateWords(cameras: readonly NowCamera[], settings: Pick<AnalysisSettings, 'detector' | 'models'> | null): string {
  const analysis = cameras.map((camera) => camera.health?.analysis).find((each) => each?.failed_update && each.model);
  if (!analysis?.failed_update || !analysis.model) return '';
  const [name, version] = analysis.failed_update.split('@');
  const [, stays] = analysis.model.split('@');
  const listed = settings?.models?.find((each) => modelValue(each) === analysis.failed_update);
  const model = listed ? modelName(listed) : name.replace(/-ane$/, '');
  // The same version's package for the Neural Engine, where the plain one goes on: the numbers would say nothing.
  if (version === stays) return `The Neural Engine version of ${model} didn’t load, so detection stays on the GPU.`;
  return `Version ${version} of ${model} didn’t load, so detection stays on ${stays}.`;
}

/** Why every camera is looked at less often, and what to do about it. */
function slowedWords({ model: running, detector: place }: AnalysisHealth, settings: Pick<AnalysisSettings, 'detector' | 'models'> | null): string {
  const model = settings?.models?.find((each) => modelValue(each) === running);
  // The package that runs says where: one for the Neural Engine runs nowhere else, and the plain ones run on the GPU,
  // which is all a Mac without a Neural Engine has. By its name while the list doesn't hold it. A server that finds out
  // itself what it runs on (Linux) says so.
  const neural = model ? forNeuralEngine(model) : /-ane@/.test(running ?? '');
  const engine = place ? (place.on === 'processor' ? 'processor' : 'graphics card') : neural ? 'Neural Engine' : 'GPU';
  // Nothing is smaller than Small, so there it isn't said.
  const smallest = /-small$/.test(model?.model ?? running?.replace(/(-ane)?@.*$/, '') ?? '');
  const advice = !smallest ? 'Choose a smaller model, or turn detection off on some cameras.'
    : `Turn detection off on some cameras${place?.on === 'processor' ? ', or use a computer with a graphics card' : ''}.`;
  return `Detection is slowed down. The server’s ${engine} can’t keep up with every camera${model ? ` on ${modelName(model)}` : ''}, so each is checked less often, those with movement first. ${advice}`;
}

/** Detection's attention in the Settings sidebar, as Now's dot: red while Unavailable, amber while Behind, Slowed down or a newer version didn't load, nothing otherwise. */
export function detectionAttention(now: DetectorNow): Attention {
  if (now.state === 'unavailable') return { count: null, level: 'red' };
  if (now.state === 'behind' || now.state === 'slowed' || now.warning) return { count: null, level: 'amber' };
  return NO_ATTENTION;
}

/** A row's title, for its review ("Stills"). */
export function rowTitle(row: string): string {
  if (row === 'search') return 'Search events in words';
  const key = ROW_KEYS[row];
  return key === undefined ? row : key === 'stills' ? 'Stills' : key === 'records' ? 'Starts a recording' : ROW_TITLES[key];
}

/** The keys a row's value is made of: both stills keys for Stills, both of Starts a recording. */
export function rowKeys(row: string): readonly string[] {
  const key = ROW_KEYS[row];
  if (key === 'stills') return STILLS_KEYS;
  if (key === 'records') return [RECORD, 'motion_records'];
  return key === undefined ? [] : [key];
}

/** Each row's analysis key, for the words its lines say (`valueWords`). */
export const ROW_KEYS: Readonly<Record<string, AnalysisKey | 'stills' | 'records'>> = {
  detect: 'enabled',
  schedule: 'schedule',
  'schedule-all': 'schedule',
  stills: 'stills',
  records: 'records',
  'motion-notifies': 'motion_notifies',
  source: 'source',
  aspect: 'display_aspect',
  'mask-overlays': 'mask_overlays',
  'overlay-view': 'overlay_view',
  'duplicate-iou': 'duplicate_iou',
  'duplicate-contained': 'duplicate_contained',
  'min-confidence': 'min_confidence',
  'strong-confidence': 'strong_confidence',
  'detail-tiles': 'detail_tiles',
  'detected-by': 'detected_by',
};
