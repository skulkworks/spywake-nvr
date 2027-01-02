// The right-click menu of an event's row, as the apps': Open, Save event, Send a link… and Share. What it offers, the picture it shares, and saving a row
// that isn't open in a player, through the same request, checks and words as the player's Save event (`camera-save.ts`).
import type { Footage, IncidentItem, Range } from '../lib/sw/api';
import type { Control } from '../lib/sw/control';
import { eventSaveState, rangeSaveState, refusal, rowEvent, saveEvent, download, type ExportAbility, type RowSpan, type SaveOutcome } from './camera-save';
import { SEND_A_LINK } from './clip-links';
import { recordingOf } from './camera-dock';
import { knownOldest } from './camera-transport';

export type RowEntry = {
  readonly id: 'open' | 'save' | 'link' | 'share';
  readonly label: string;
  readonly disabled?: boolean;
  /** Starts a new group: a line is drawn above it. */
  readonly group?: true;
};

/** `saves`: the event has footage to save now. `shares`: this browser can share a picture, and the event has one; else Share isn't there. `sends`: this person can send clips with a link. */
export function rowEntries(state: { readonly saves: boolean; readonly shares: boolean; readonly sends?: boolean }): RowEntry[] {
  return [
    { id: 'open', label: 'Open' },
    { id: 'save', label: 'Save event', disabled: !state.saves, group: true },
    ...(state.sends ? [{ id: 'link', label: SEND_A_LINK, disabled: !state.saves } as const] : []),
    ...(state.shares ? [{ id: 'share', label: 'Share' } as const] : []),
  ];
}

/** What each entry does, with the row it was drawn for: the list lets go of the row as the menu closes, which is before. */
export function rowRuns<Row>(row: Row, does: { readonly [id in RowEntry['id']]?: (row: Row) => void }): Record<RowEntry['id'], () => void> {
  const run = (id: RowEntry['id']) => () => does[id]?.(row);
  return { open: run('open'), save: run('save'), link: run('link'), share: run('share') };
}

/** The width to share a picture at: the widest there is of it. */
export const sharedWidth = (snapshot: NonNullable<IncidentItem['snapshot']>): number => Math.max(...snapshot.widths);

/** The camera's recordings as far as a save goes by them, or null while it has none. */
export type SaveFrom = { readonly mainUs: number | null; readonly mainAbsent: boolean };

export function saveFrom(footageMirror: boolean, footage: ReadonlyMap<string, Footage> | null, cameraId: string): SaveFrom | null {
  const recording = recordingOf(footageMirror, footage, cameraId);
  if (recording.kind === 'none') return null;
  return knownOldest({ earliestUs: null, mainEarliestUs: null }, recording.kind === 'entry' ? recording.footage : null);
}

/** Whether a row can be saved now: its camera records or has recorded, and there is footage of it. */
export function rowSaves(row: RowSpan, from: SaveFrom | null, nowUs: number, ability: ExportAbility | null): boolean {
  return from !== null && ability !== null && eventSaveState(rowEvent(row), nowUs, from, ability).kind === 'ready';
}

/** How long after a clip was accepted a refusal may be about that clip's own place (api.md). */
const EXPORT_RESERVATION_MS = 10_000;
let lastSavedAt = -Infinity;

/** Saves a row with 3 s either side, or `part`, a later part of it after a change of the camera's video format. `sound`: whether a range is asked for with its sound. */
export async function saveRow(
  client: Pick<Control, 'exportHead' | 'origin'>,
  row: RowSpan,
  camera: { readonly id: string; readonly name: string; readonly from: SaveFrom },
  at: { readonly nowUs: number; readonly timeZone: string; readonly ability: ExportAbility },
  part: { readonly range: Range; readonly part: number } | null = null,
  save: typeof download = download,
  sound: (range: Range) => boolean = () => false,
): Promise<SaveOutcome> {
  const state = part ? rangeSaveState(part.range, at.nowUs, camera.from, at.ability) : eventSaveState(rowEvent(row), at.nowUs, camera.from, at.ability);
  if (state.kind !== 'ready') return { kind: 'failed', text: state.reason, offer: null };
  const outcome = await saveEvent({
    check: async (query) => {
      const head = await client.exportHead(camera.id, query);
      if (!head) return { kind: 'unreachable' };
      const header = (field: string) => head.headers.get(field);
      return head.status >= 200 && head.status < 300 ? { kind: 'ok', header } : refusal(head.status, header);
    },
    download: (path, fileName) => save(client.origin + path, fileName),
  }, {
    cameraId: camera.id, cameraName: camera.name, range: state.range, ability: at.ability, nowUs: at.nowUs, timeZone: at.timeZone, sound: sound(state.range),
    askedMomentsAgo: performance.now() - lastSavedAt < EXPORT_RESERVATION_MS,
  }, part?.part ?? 1);
  if (outcome.kind === 'saving') lastSavedAt = performance.now();
  return outcome;
}
