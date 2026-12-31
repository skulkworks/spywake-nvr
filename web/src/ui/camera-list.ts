// The camera list: one builder for everything that goes through the cameras in order on
// the camera screen and beside the grid. The grid's cameras (Active) come first, in the grid's order, with the number
// keys 1–0; then the Hidden cameras, in the catalog's order, under "Hidden from the grid", without number keys.
// Disabled cameras are not in the list; the all-cameras timeline puts them last, under "Disabled". The switcher's rows,
// the swipes, the camera screen's number keys and the timeline's rows all read it, so they can never disagree.
import type { CatalogCamera } from './cameras';
import { numberKeyFor } from './grid-screen';

export type CameraLists = {
  /** The grid's cameras (Active), in the grid's order: what the number keys open. */
  readonly grid: readonly string[];
  /** Hidden cameras, in the catalog's order. */
  readonly hidden: readonly string[];
  /** Disabled cameras, in the catalog's order. */
  readonly disabled: readonly string[];
};

/**
 * The lists for the catalog `cameras` (in the catalog's order) and the grid's order of its cameras (`gridOrder` in
 * camera-screen.ts). The grid's order is taken only for cameras that are Active: an ID it names that is not, or no
 * longer, in the catalog is left out, and an Active camera it lacks goes after the others in the catalog's order.
 */
export function cameraLists(cameras: readonly CatalogCamera[], gridOrder: readonly string[]): CameraLists {
  const active = new Set(cameras.filter((camera) => camera.state === 'active').map((camera) => camera.id));
  const grid: string[] = [];
  for (const id of gridOrder) if (active.delete(id)) grid.push(id);
  for (const camera of cameras) if (active.delete(camera.id)) grid.push(camera.id);
  return {
    grid,
    hidden: cameras.filter((camera) => camera.state === 'hidden').map((camera) => camera.id),
    disabled: cameras.filter((camera) => camera.state === 'disabled').map((camera) => camera.id),
  };
}

/** The camera list's order: the grid's cameras, then the Hidden ones. What the switcher shows and a swipe follows. */
export function listOrder(lists: CameraLists): string[] {
  return [...lists.grid, ...lists.hidden];
}

/** The number key a camera in the list has: the grid's first ten have 1–9 and 0, a Hidden camera none. */
export function listNumberKey(lists: CameraLists, id: string): string | null {
  const at = lists.grid.indexOf(id);
  return at === -1 ? null : numberKeyFor(at);
}

/** The camera a number key opens: one of the grid's first ten cameras, never a Hidden one; null for any other key. */
export function cameraForListKey(key: string, lists: CameraLists): string | null {
  if (!/^[0-9]$/.test(key)) return null;
  return lists.grid[key === '0' ? 9 : Number(key) - 1] ?? null;
}
