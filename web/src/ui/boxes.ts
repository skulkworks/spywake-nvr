// Boxes on the page: the box settings as the media worker takes them, the chip beside the
// camera screen's clock that says why boxes are missing or late, and the words the Boxes menu uses for the live hold.
// Plain TypeScript, tested without a browser.
import { derived, type Readable } from 'svelte/store';
import { HOLD_CAP_US } from '../lib/sw/live-hold';
import type { BoxStyle } from '../lib/sw/box-paint';
import type { BoxSettings } from '../lib/sw/box-settings';
import type { DeviceSettings } from './device-settings';
import type { ViewingRules } from './viewing-rules';
import { keyPicturesOnly, speedLabel } from './camera-transport';

/**
 * The box settings as the media worker takes them: what stays per device (boxes on, the classes, the live hold) from
 * this device, and how boxes are drawn from `style`, the rules (`viewing-rules.ts`).
 */
export function boxSettingsOf(device: DeviceSettings, style: BoxStyle): BoxSettings {
  return {
    on: device.boxes,
    classes: { person: device.boxesPeople, vehicle: device.boxesVehicles, animal: device.boxesAnimals, other: device.boxesOther },
    live: device.liveHold,
    style: { ...style },
  };
}

/**
 * Sends the whole box settings with `send` now and whenever one of them changes, from this device's settings or the
 * rules (not when another setting does); returns what stops it. The page calls it once, with the media worker's
 * `setBoxSettings`: a change of `/viewing` reaches the worker as a device setting does, so a kept picture (a paused
 * one, the live hold's) is drawn again with it.
 */
export function followBoxSettings(
  device: Readable<DeviceSettings>, rules: Readable<Pick<ViewingRules, 'boxes'>>, send: (settings: BoxSettings) => void,
): () => void {
  let last = '';
  return derived([device, rules], ([$device, $rules]) => boxSettingsOf($device, $rules.boxes)).subscribe((settings) => {
    const key = JSON.stringify(settings);
    if (key === last) return;
    last = key;
    send(settings);
  });
}

export type ChipInput = {
  /** Boxes are on for this device (and the camera is analysed: otherwise there is no chip to show). */
  readonly boxes: boolean;
  /** Health says detection is paused for this camera. */
  readonly paused: boolean;
  /** Health says the camera's analysis has failed: no boxes chip at all. */
  readonly failed: boolean;
  /** Health warns `overlays_unaligned` on the stream on screen. */
  readonly unaligned: boolean;
  /** The screen shows live, not recorded footage. */
  readonly live: boolean;
  readonly playing: boolean;
  /** The recorded speed, in quarters of normal speed. */
  readonly speedQuarters: number;
  /** How far behind the live view's boxes are (µs), or null when they are not. */
  readonly behindUs: number | null;
};

type BoxesChip = { readonly kind: 'paused' | 'unavailable' | 'fast' | 'behind'; readonly text: string; readonly title: string };

/**
 * The chip beside the clock that says why boxes are missing or late, or null: one at a time, the first that applies of
 * detection paused, boxes unavailable on this stream, no boxes at 8× and faster (recorded, playing), and boxes behind
 * (live). None while boxes are off: nothing is missing then.
 */
export function boxesChip(input: ChipInput): BoxesChip | null {
  if (!input.boxes || input.failed) return null;
  if (input.paused) return { kind: 'paused', text: 'Detection paused', title: 'Detection is paused for this camera. Recording carries on.' };
  if (input.unaligned) return { kind: 'unavailable', text: 'Boxes unavailable', title: 'The server cannot line up boxes with this stream' };
  if (!input.live && input.playing && keyPicturesOnly(input.speedQuarters)) {
    const speed = speedLabel(input.speedQuarters);
    return { kind: 'fast', text: `No boxes at ${speed}`, title: `Only key pictures play at ${speed}. Boxes come back at 4× and slower.` };
  }
  if (input.live && input.behindUs !== null) {
    const seconds = (Math.ceil(input.behindUs / 100_000) / 10).toFixed(1);
    return { kind: 'behind', text: `Boxes behind · ${seconds} s`, title: 'Detection is running behind this picture, so boxes may be estimated or missing' };
  }
  return null;
}

/**
 * What the live hold costs, for the Boxes menu: the hold the boxes of the view on screen need (µs), at most what the
 * view can hold (`capUs`: 0.4 s, or less where its queue carries less), or "about 0.2 s" before the view knows (no
 * Timing yet). `lineUs`: what the pictures need to play evenly on a slow connection, while live is held for that.
 */
export function holdWords(neededUs: number | null, capUs = HOLD_CAP_US, lineUs: number | null = null): string {
  if (lineUs) return `Live is held ${Number((lineUs / 1_000_000).toFixed(2))} s so it plays evenly on this connection`;
  if (!neededUs) return 'Live is held about 0.2 s so boxes sit on the picture';
  const seconds = Math.min(neededUs, capUs, HOLD_CAP_US) / 1_000_000;
  return `Live is held ${Number(seconds.toFixed(2))} s so boxes sit on the picture`;
}
