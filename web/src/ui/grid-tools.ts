// What the top bar's tools need of the grid on screen ("The grid's tools"): how its tiles show their
// pictures, which cameras are on it, and the performance totals beside Live. The grid screen writes them and clears
// them when it goes; the top bar draws from them.
import { writable } from 'svelte/store';
import type { PictureFit } from './grid';
import type { MenuItem } from './ActionMenu.svelte';
import { ICONS } from './grid-icons';
import type { GridTotals } from './grid-readout';

export type ListedCamera = { readonly id: string; readonly name: string };

/** Which cameras are on the grid, for the admins who may change it. */
export type GridVisibility = {
  /** The cameras on the grid, in the order drawn. */
  readonly shown: readonly ListedCamera[];
  readonly hidden: readonly ListedCamera[];
  /** A change can be sent now. */
  readonly writable: boolean;
  /** Hides the camera on every device, or shows it again. */
  readonly set: (camera: ListedCamera, visible: boolean) => void;
};

/** Camera visibility's words: its button, its two menus, and what a change did. The apps' `GridWords` has the same. */
export const VISIBILITY = { button: 'Camera visibility', hide: 'Hide cameras', show: 'Show hidden cameras' } as const;
export const visibilityChanged = (name: string, visible: boolean) =>
  visible ? `${name} is on the grid again, on every device.` : `${name} is hidden on every device. ${VISIBILITY.button} shows it again.`;

/** What Camera visibility offers: a menu to hide cameras and one to show the hidden ones, or the cameras of one of them. */
export function visibilityMenu(lists: GridVisibility, part: 'hide' | 'show' | null, open: (part: 'hide' | 'show') => void): MenuItem[] {
  const disabled = !lists.writable;
  const cameras = part === null ? [] : lists[part === 'hide' ? 'shown' : 'hidden'];
  if (cameras.length) return cameras.map((camera) => ({
    id: camera.id, label: camera.name, icon: part === 'hide' ? ICONS.hide : ICONS.visible, disabled, run: () => lists.set(camera, part === 'show'),
  }));
  return [
    ...(lists.shown.length ? [{ id: 'hide-cameras', label: VISIBILITY.hide, icon: ICONS.hide, disabled, opens: true, run: () => open('hide') }] : []),
    ...(lists.hidden.length ? [{ id: 'show-cameras', label: VISIBILITY.show, icon: ICONS.visible, disabled, opens: true, run: () => open('show') }] : []),
  ];
}

/** The all-cameras timeline's button, for whether it is open now. */
export const overviewLabel = (open: boolean) => `${open ? 'Hide' : 'Show'} all-cameras timeline`;

export type GridTools = {
  /** Fill or Whole, as this device has it for this grid. */
  readonly pictures: PictureFit;
  readonly setPictures: (pictures: PictureFit) => void;
};

/** There while the grid has tiles and is not being arranged; null otherwise, and then the bar has none of its tools. */
export const gridTools = writable<GridTools | null>(null);

/** There for an admin on a server whose cameras can be hidden, also with no camera on the grid; null while it is arranged. */
export const gridVisibility = writable<GridVisibility | null>(null);

/** The grid has just opened and its cameras' live pictures are still on their way (`awaitsPictures`). */
export const gridOpening = writable(false);

/** The totals while the performance figures are on and tiles are live; null otherwise. */
export const gridTotals = writable<GridTotals | null>(null);
