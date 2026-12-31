// Settings → Viewing's writes: each row changes one field of the server's Viewing item
// (`PUT /viewing`, admin, If-Match) through the settings writer (`ItemWriter`), so a
// 412 compares the field the row changes
// and sends it again once when only another field moved, an unclear outcome shows what the server has,
// and an accepted save follows the sign-in. The row's progress and retries belong to the page.
//
// A stored mirror item may predate an optional field: a body leaves out what the item doesn't have, and the server
// keeps what it has.
import type { Item_for_Viewing, PutViewing, Viewing } from '../../lib/sw/api';
import { versionTag, type Result } from '../../lib/sw/control';
import type { Change, Item, Outcome, ReplaceAdapter } from './engine';
import { outcomeLine, type RowLine } from './lines';
import { DEFAULT_TIME_FORMAT, type TimeFormat } from '../time-format';

/** The fields of Viewing a row changes, one each. */
export type ViewingField = keyof Viewing & ('not_moving' | 'labels' | 'tile_boxes' | 'plain_motion' | 'plain_motion_tiles' | 'not_moving_labels' | 'time_format');

/** The calls the writes make: the control client's. */
export type ViewingClient = {
  viewing(signal?: AbortSignal): Promise<Result<Item_for_Viewing>>;
  putViewing(body: PutViewing, match: string, signal?: AbortSignal): Promise<Result<Item_for_Viewing>>;
};

/** What a PUT sends of `value`: every field a row changes, without the optional ones it doesn't have. */
export function viewingBody(value: Viewing): PutViewing {
  const { not_moving, labels, tile_boxes, plain_motion, plain_motion_tiles, not_moving_labels, time_format } = value;
  const body: PutViewing = { not_moving, labels, tile_boxes, plain_motion };
  if (plain_motion_tiles != null) body.plain_motion_tiles = plain_motion_tiles;
  if (not_moving_labels != null) body.not_moving_labels = not_moving_labels;
  if (time_format != null) body.time_format = time_format;
  return body;
}

/**
 * A 412 the server gave a write: the version the refused attempt was sent with, and the
 * server's `current_version` when the answer gave one.
 */
export type Refusal = { readonly sent: number; readonly current: number | null };

/**
 * After a 412 whose read again failed, whether the row may take a value again from the mirror: its item is newer than
 * the refused attempt and at least the server's current version then, so an item from before the
 * refusal never ends it. A read that answers ends it too.
 */
export function rereadRecovered(refusal: Refusal, mirror: Item<Viewing> | null): boolean {
  return mirror !== null && mirror.version > refusal.sent && (refusal.current === null || mirror.version >= refusal.current);
}

const itemOf = (result: Result<Item_for_Viewing>): Result<Item<Viewing>> => (
  result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result);

/**
 * Replace for the Viewing item. `mirrored` gives the mirror's copy (a 412 uses it when newer than what was sent);
 * `refused` is told every 412 a PUT gets.
 */
export function viewingAdapter(client: ViewingClient, options: {
  readonly mirrored: () => Item<Viewing> | null;
  readonly refused?: (refusal: Refusal) => void;
  /** Told every GET that didn't answer with the item. */
  readonly unanswered?: (failure: Extract<Result<unknown>, { ok: false }>) => void;
  /** The page the change is made on, where it isn't Viewing. */
  readonly page?: { readonly href: string; readonly setting: string };
}): ReplaceAdapter<Viewing> {
  return {
    target: { key: 'viewing', href: '/settings/viewing', pages: ['/settings/viewing', '/settings/server'], setting: 'Viewing settings', ...options.page },
    read: async (signal) => {
      const result = await client.viewing(signal);
      // Stopped, or out of time: whatever came is no answer.
      if (signal?.aborted) return result.ok ? { ok: false, kind: 'network', message: 'Stopped.' } : result;
      if (!result.ok) options.unanswered?.(result);
      return itemOf(result);
    },
    write: async (value, version, signal) => {
      const result = await client.putViewing(viewingBody(value), versionTag(version), signal);
      if (!result.ok && result.kind === 'api' && result.status === 412) {
        options.refused?.({ sent: version, current: result.error.current_version ?? null });
      }
      return itemOf(result);
    },
    fields: (value, key) => fieldValue(key as ViewingField, value),
    mirrored: options.mirrored,
  };
}

/** One row's change: its field set to `value`. */
export function fieldChange<F extends ViewingField>(field: F, value: NonNullable<Viewing[F]>): Change<Viewing> {
  return { fields: [field], apply: (current) => ({ ...current, [field]: value }) };
}

/** One choice of a row: its value, its label on the control, and its words in a sentence and on a button. */
type ViewingChoice<V extends string> = { readonly value: V; readonly label: string; readonly words: string; readonly button: string };

export const NOT_MOVING: readonly ViewingChoice<Viewing['not_moving']>[] = [
  { value: 'faint', label: 'Faint', words: 'faint', button: 'Faint' },
  { value: 'shown', label: 'Shown', words: 'shown', button: 'Shown' },
  { value: 'hidden', label: 'Hidden', words: 'hidden', button: 'Hidden' },
];
export const LABELS: readonly ViewingChoice<Viewing['labels']>[] = [
  { value: 'class', label: 'Class', words: 'class', button: 'Class' },
  { value: 'class_confidence', label: 'Class and confidence', words: 'class and confidence', button: 'Class and Confidence' },
];
export const TILE_BOXES: readonly ViewingChoice<Viewing['tile_boxes']>[] = [
  { value: 'from_320', label: 'From 320 px', words: 'from 320 px', button: 'From 320 px' },
  { value: 'never', label: 'Never', words: 'never', button: 'Never' },
];
export const PLAIN_MOTION: readonly ViewingChoice<Viewing['plain_motion']>[] = [
  { value: 'faint', label: 'Faint mark', words: 'faint mark', button: 'Faint Mark' },
  { value: 'listed', label: 'Listed', words: 'listed', button: 'Listed' },
  { value: 'hidden', label: 'Hidden', words: 'hidden', button: 'Hidden' },
];
export const TIME_FORMAT: readonly ViewingChoice<TimeFormat>[] = [
  { value: '24h', label: '24-hour', words: '24-hour', button: '24-Hour' },
  { value: '12h', label: '12-hour', words: '12-hour', button: '12-Hour' },
];
const SWITCH_CHOICES: readonly ViewingChoice<'off' | 'on'>[] = [
  { value: 'off', label: 'Off', words: 'off', button: 'Off' },
  { value: 'on', label: 'On', words: 'on', button: 'On' },
];

/** Each field's choices. */
export const CHOICES: { readonly [F in ViewingField]: readonly ViewingChoice<string>[] } = {
  not_moving: NOT_MOVING,
  labels: LABELS,
  tile_boxes: TILE_BOXES,
  plain_motion: PLAIN_MOTION,
  plain_motion_tiles: SWITCH_CHOICES,
  not_moving_labels: SWITCH_CHOICES,
  time_format: TIME_FORMAT,
};

/** A field's value as `field` reads in a sentence; a missing switch reads as off, a missing time format as 24-hour. */
export function fieldValue(field: ViewingField, value: Viewing): string {
  return value[field] ?? (field === 'time_format' ? DEFAULT_TIME_FORMAT : 'off');
}

/** The choice `field` has in `value`, or null for a value this client does not know. */
export function choiceOf(field: ViewingField, value: Viewing): ViewingChoice<string> | null {
  const now = fieldValue(field, value);
  return CHOICES[field].find((choice) => choice.value === now) ?? null;
}

/** How a row's lines say a value of `field`: "class and confidence", "faint mark". */
export function sayField(field: ViewingField, value: Viewing): string {
  return choiceOf(field, value)?.words ?? fieldValue(field, value);
}

/** The line of a row whose write met a 412 and whose current setting couldn't be read: nothing is offered until it is. */
export const UNREAD = 'Changed on another device a moment ago, so your change wasn’t made. The current setting couldn’t be read; try again in a moment.';

/** The line an outcome leaves under a row, with these pages' words on its button ("Change to Class and Confidence"). */
export function viewingLine(field: ViewingField, outcome: Outcome<Viewing>, base: Viewing): RowLine | null {
  // The item is the server's own and is never deleted: a 404 is a server that doesn't have the setting.
  if (outcome.kind === 'gone') return { tone: 'slow', text: 'The server doesn’t have this setting now, so your change wasn’t made.' };
  const line = outcomeLine(outcome, { say: (value) => sayField(field, value), shown: base });
  if (line?.action?.kind !== 'change-to' || outcome.kind !== 'conflict') return line;
  const button = choiceOf(field, outcome.wanted)?.button;
  return button ? { ...line, action: { ...line.action, label: `Change to ${button}` } } : line;
}
