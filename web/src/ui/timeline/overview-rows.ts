// The all-cameras timeline's rows: the camera list's order, which is the grid's cameras
// in the order drawn, then a divider "Hidden from the grid" and the Hidden cameras, then a divider "Disabled" and the
// Disabled cameras, faded and opening nothing. A divider takes one row's height, so every row keeps the same height
// and the sheet's arithmetic (hit tests, painting, the card's place) stays one row per slot.
import type { CatalogCamera } from '../cameras';
import type { CameraLists } from '../camera-list';

export type OverviewRow = {
  readonly id: string;
  /** The camera's name; for a divider, its words. */
  readonly name: string;
  /**
   * `camera`: a row that opens its camera (a grid or Hidden camera); `disabled`: a Disabled camera's row, drawn faded
   * and opening nothing; `divider`: a 1 px line with words between the groups, which draws nothing else.
   */
  readonly kind: 'camera' | 'disabled' | 'divider';
  /** This device may play the camera's recordings (the playback grant): only then is its coverage asked for. */
  readonly playback: boolean;
  /** The camera's state is offline: its row draws the offline tail. */
  readonly offline: boolean;
};

export const HIDDEN_DIVIDER = 'Hidden from the grid';
export const DISABLED_DIVIDER = 'Disabled';

export type OverviewRowsInput = {
  /** The camera list over the grid's order as drawn (`cameraLists`). */
  readonly lists: CameraLists;
  readonly cameras: readonly CatalogCamera[];
  /** An admin may play back every camera; anyone else by their grants. */
  readonly admin: boolean;
  readonly grants: readonly { readonly camera_id: string; readonly playback: boolean }[];
  /** Whether the camera's state is offline (its tile's tone), for the grid's and Hidden cameras. */
  readonly offline: (id: string) => boolean;
};

/**
 * The rows. A grid or Hidden camera has a row whether or not this person may play it back (a live-only row opens it
 * live); a Disabled camera has one only with playback, since its row shows nothing but its old coverage
 * and events, and opens nothing. A divider is there only above a group that has a row.
 */
export function overviewRows(input: OverviewRowsInput): OverviewRow[] {
  const byId = new Map(input.cameras.map((camera) => [camera.id, camera]));
  const playback = new Map(input.grants.map((grant) => [grant.camera_id, grant.playback]));
  const canPlay = (id: string) => input.admin || (playback.get(id) ?? false);
  const rows: OverviewRow[] = [];
  const add = (ids: readonly string[], kind: 'camera' | 'disabled', divider: string | null) => {
    const group: OverviewRow[] = [];
    for (const id of ids) {
      const camera = byId.get(id);
      if (!camera) continue;
      const play = canPlay(id);
      if (kind === 'disabled' && !play) continue;
      group.push({ id, name: camera.name, kind, playback: play, offline: kind === 'camera' && input.offline(id) });
    }
    if (group.length && divider !== null) rows.push({ id: `divider:${divider}`, name: divider, kind: 'divider', playback: false, offline: false });
    rows.push(...group);
  };
  add(input.lists.grid, 'camera', null);
  add(input.lists.hidden, 'camera', HIDDEN_DIVIDER);
  add(input.lists.disabled, 'disabled', DISABLED_DIVIDER);
  return rows;
}

/** The same rows in the same order with the same names, kinds, grants and states. */
export function sameOverviewRows(a: readonly OverviewRow[], b: readonly OverviewRow[]): boolean {
  return a.length === b.length && a.every((row, i) => {
    const other = b[i];
    return row.id === other.id && row.name === other.name && row.kind === other.kind && row.playback === other.playback && row.offline === other.offline;
  });
}

/** Whether the sheet has anything to show from a grid with no tiles: a Hidden or Disabled camera that can be played back. */
export function overviewWithoutTiles(rows: readonly OverviewRow[]): boolean {
  return rows.some((row) => row.kind !== 'divider' && row.playback);
}
