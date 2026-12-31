// The box lab's scenes: invented boxes over a drawn two-tone background, never a camera picture, at the
// sizes it is checked at. Plain TypeScript; BoxLab.svelte draws them with the media worker's own painter.
import { DEFAULT_BOX_STYLE, type BoxFocus, type BoxStyle } from '../../lib/sw/box-paint';
import type { PictureView } from '../../lib/sw/decoder';
import { Overlays, type DrawnBox } from '../../lib/sw/overlays';

export type Light = 'day' | 'night' | 'snow';

/** One canvas of the lab: its CSS size, the part of the picture it draws (a zoom), and a framed tile's window onto it. */
export type LabView = {
  readonly id: string;
  readonly title: string;
  readonly width: number;
  readonly height: number;
  readonly view?: PictureView;
  readonly tile?: boolean;
  /** A framed tile: the tile's size; the canvas (the whole picture) is centred behind it and clipped. */
  readonly frame?: { readonly width: number; readonly height: number };
  readonly scene: 'yard' | 'fades' | 'edge';
};

const person = { classCode: 1, parent: 1, className: 'person' } as const;
const vehicle = { classCode: 2, parent: 2, className: 'vehicle' } as const;

function box(identity: string, x: number, y: number, width: number, height: number, extra: Partial<DrawnBox>): DrawnBox {
  return {
    identity, trackId: identity, x, y, width, height, classCode: 1, parent: 1, className: 'person', confidence: 0.91, status: 'measured',
    dashed: false, still: false, opacity: 1, number: 1, firstUs: 0, measuredUs: 0, ...extra,
  };
}

/**
 * A front yard: two people walking (PERSON 1 and 2), a car arriving that the server has not measured for a moment
 * (estimated, dashed), a parked car (not moving, faint), a deer far off, a parcel (a class with no parent, off-white),
 * and a third person at the top edge whose label cannot go above.
 */
export const YARD: readonly DrawnBox[] = [
  box('p1', 0.30, 0.42, 0.06, 0.26, { ...person, number: 1, firstUs: -8_000_000 }),
  box('p2', 0.385, 0.45, 0.055, 0.24, { ...person, number: 2, confidence: 0.87 }),
  box('p3', 0.12, 0.012, 0.05, 0.14, { ...person, number: 3, confidence: 0.78 }),
  box('car', 0.6, 0.5, 0.2, 0.18, { ...vehicle, number: 1, status: 'estimated', dashed: true, confidence: 0.83 }),
  box('parked', 0.03, 0.56, 0.21, 0.17, { ...vehicle, number: 2, still: true, confidence: 0.95 }),
  box('deer', 0.8, 0.3, 0.035, 0.05, { classCode: 30, parent: 3, className: 'deer', confidence: 0.7 }),
  box('parcel', 0.47, 0.72, 0.03, 0.045, { classCode: 80, parent: 0, className: 'package', confidence: 0.66 }),
];

/**
 * Just outside a 1×2 framed tile's crop (x 127 to 367 of a 494 × 278 px picture): a person walking whose box ends half
 * a pixel left of it, and a parked car whose box starts half a pixel right of it. Neither line may reach into the tile;
 * the person gets a notch.
 */
export const EDGE: readonly DrawnBox[] = [
  box('mover', 87 / 494, 100 / 278, 39.5 / 494, 80 / 278, { ...person }),
  box('parked', 367.5 / 494, 120 / 278, 40 / 494, 30 / 278, { ...vehicle, still: true, confidence: 0.95 }),
];

const T = 1_800_000_000_000_000;

/**
 * Fades from the real box model: a person whose track began 60 ms before the picture (half way through its 120 ms
 * fade-in) and one whose track ended 100 ms before it (half way through its 200 ms fade-out).
 */
export function fadeScene(): DrawnBox[] {
  const overlays = new Overlays();
  const sample = (at: number, id: string, x: number) =>
    overlays.push({ kind: 'tracks', sampleUs: T + at, entries: [{ op: 'measured', id, box: { classCode: 1, confidence: 0.9, x, y: 0.35, width: 0.08, height: 0.3 } }] });
  overlays.at(T - 1_000_000);
  for (let at = -900_000; at <= -100_000; at += 100_000) sample(at, 'leaving', 0.6);
  overlays.push({ kind: 'tracks', sampleUs: T - 100_000, entries: [{ op: 'end', id: 'leaving' }] });
  sample(-60_000, 'arriving', 0.25);
  sample(40_000, 'arriving', 0.25);
  return overlays.at(T, 9 / 16, true);
}

export const VIEWS: readonly LabView[] = [
  { id: 'camera-360', title: 'Camera view, 360 px (small: no labels)', width: 360, height: 203, scene: 'yard' },
  { id: 'camera-640', title: 'Camera view, 640 px (medium)', width: 640, height: 360, scene: 'yard' },
  { id: 'camera-1440', title: 'Camera view, 1440 px (large)', width: 1440, height: 810, scene: 'yard' },
  { id: 'zoom-2', title: '640 px zoomed 2× (drawn 1280 px: large)', width: 640, height: 360, view: { x: 0.2, y: 0.3, w: 0.5, h: 0.5 }, scene: 'yard' },
  { id: 'zoom-4', title: '640 px zoomed 4×', width: 640, height: 360, view: { x: 0.25, y: 0.38, w: 0.25, h: 0.25 }, scene: 'yard' },
  { id: 'phone-zoom-2', title: '390 px phone zoomed 2× (medium line, no labels)', width: 390, height: 219, view: { x: 0.2, y: 0.3, w: 0.5, h: 0.5 }, scene: 'yard' },
  { id: 'tile-640', title: '2×2 featured tile, 640 px', width: 640, height: 360, tile: true, scene: 'yard' },
  { id: 'tile-400', title: '1×1 tile, 400 px', width: 400, height: 225, tile: true, scene: 'yard' },
  { id: 'tile-240', title: '1×1 tile, 240 px (no boxes)', width: 240, height: 135, tile: true, scene: 'yard' },
  { id: 'framed', title: '1×2 framed tile, 240 × 278 px', width: 494, height: 278, tile: true, frame: { width: 240, height: 278 }, scene: 'yard' },
  { id: 'framed-edge', title: '1×2 framed tile, boxes just outside it', width: 494, height: 278, tile: true, frame: { width: 240, height: 278 }, scene: 'edge' },
  { id: 'fades', title: 'Fades: half in, half out (640 px)', width: 640, height: 360, scene: 'fades' },
];

/** The lab's choices from its address: `still=`, `label=`, `grid=` (the owner's undecided items), `focus=`, `light=`. */
export function labOptions(search: string): { style: BoxStyle; focus: BoxFocus | null; light: Light } {
  const query = new URLSearchParams(search);
  const pick = <T extends string>(name: string, values: readonly T[], fallback: T) => {
    const value = query.get(name) as T | null;
    return value && values.includes(value) ? value : fallback;
  };
  const style: BoxStyle = {
    stillLabels: pick('still-labels', ['off', 'on'], DEFAULT_BOX_STYLE.stillLabels),
    still: pick('still', ['faint', 'shown', 'hidden'], DEFAULT_BOX_STYLE.still),
    label: pick('label', ['class', 'confidence'], DEFAULT_BOX_STYLE.label),
    tiles: pick('grid', ['from-320', 'never'], DEFAULT_BOX_STYLE.tiles),
  };
  const focus = query.get('focus');
  return { style, focus: focus ? { identity: focus, selected: query.get('selected') === '1', pts: 0, zone: query.get('zone') ?? undefined } : null,
    light: pick('light', ['day', 'night', 'snow'], 'day') };
}

/** The drawn background: sky and ground in two flat tones, split at 45 % of the picture's height. */
export const BACKGROUND: Record<Light, { sky: string; ground: string }> = {
  day: { sky: '#7f97ad', ground: '#4d5a43' },
  night: { sky: '#2b2b2b', ground: '#3d3d3d' },
  snow: { sky: '#e9eef2', ground: '#f6f7f8' },
};
export const HORIZON = 0.45;
