// Settings → This device and Account: the grid layout's summary, the live picture's
// words with this browser's own measure of how long boxes take, and a viewer's cameras from the grants joined to the
// catalog. Plain TypeScript, tested without a browser.
import type { Grant } from '../../lib/sw/api';
import { HOLD_CAP_US } from '../../lib/sw/live-hold';
import type { SavedLayout } from '../grid/saved';
import { livePictureHelp } from './device-rows';

type GrantedCamera = { readonly id: string; readonly name: string; readonly live: boolean; readonly playback: boolean; readonly sound: boolean; readonly talk: boolean };

/** The cameras a viewer may see: each grant whose camera is still in the catalog, in the catalog's order. */
export function grantedCameras(
  grants: readonly Pick<Grant, 'camera_id' | 'live' | 'playback' | 'sound' | 'talk'>[],
  catalog: readonly { readonly id: string; readonly name: string }[] | null,
): GrantedCamera[] {
  if (!catalog) return [];
  const byCamera = new Map(grants.map((grant) => [grant.camera_id, grant]));
  return catalog.flatMap((camera) => {
    const grant = byCamera.get(camera.id);
    return grant ? [{ id: camera.id, name: camera.name, live: grant.live, playback: grant.playback, sound: grant.sound === true, talk: grant.live && grant.talk === true }] : [];
  });
}

const ARRANGE = 'Set with Arrange on the grid.';

/** "3 columns · North yard 2×2 · 2 tiles framed." or Fit All: what this device's grid layout is, in a line. */
export function gridSummary(layout: SavedLayout | null, names: ReadonlyMap<string, string>): string {
  if (!layout) return `Fit All, in the camera order. ${ARRANGE}`;
  const parts = [`${layout.cols} ${layout.cols === 1 ? 'column' : 'columns'}`];
  const ids = [...layout.order, ...Object.keys(layout.spans).filter((id) => !layout.order.includes(id))];
  const larger = ids.flatMap((id) => {
    const span = layout.spans[id];
    const name = names.get(id);
    return span && name && (span[0] > 1 || span[1] > 1) ? [`${name} ${span[0]}×${span[1]}`] : [];
  });
  if (larger.length) parts.push(larger.join(', '));
  const framed = Object.keys(layout.frames).filter((id) => names.has(id)).length;
  if (framed) parts.push(`${framed} ${framed === 1 ? 'tile' : 'tiles'} framed`);
  return `${parts.join(' · ')}. ${ARRANGE}`;
}

/**
 * Live picture's help, with this view's own measure (bounded by the hold's cap), or about 0.2 s before one. A measured
 * zero (a view that can't buffer) is shown as one: the estimate is only for `null`.
 */
export function holdHelp(neededUs: number | null): string {
  if (neededUs === null) return livePictureHelp();
  return livePictureHelp(`now ${Number((Math.min(Math.max(neededUs, 0), HOLD_CAP_US) / 1_000_000).toFixed(2))} s`);
}
