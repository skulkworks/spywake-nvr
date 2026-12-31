import drivePersonUrl from './drive-person.webp?no-inline';
import driveWindUrl from './drive-wind.webp?no-inline';

// The only sample pictures the app itself shows (Settings → Viewing's example): two moments of the website's rendered
// driveway, `drive_colour.mp4` in its theme's clips, frames 210 and 0, each cropped to 960 × 540 from (320, 100). The
// drawings beside this file are the screenshot tests' camera pictures and in no build.

/** A rectangle in fractions of the full picture, with its origin at the top left. */
export type SampleBox = {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
};

/** A box of the clip's own list, whose sides are fractions of its 1280 × 720 picture, in the cropped one. */
function driveBox(left: number, top: number, right: number, bottom: number): SampleBox {
  return {
    x: (left * 1280 - 320) / 960, y: (top * 720 - 100) / 540,
    width: ((right - left) * 1280) / 960, height: ((bottom - top) * 720) / 540,
  };
}

const car = driveBox(0.6327, 0.2838, 0.9242, 0.6587);

/** The driveway with a person walking past the parked car, and the same driveway with nobody there, only the plants in the wind. */
export const driveScenes = {
  'drive-person': { url: drivePersonUrl, aspect: 16 / 9, boxes: { car, person: driveBox(0.3571, 0.4086, 0.4384, 0.8173) } },
  'drive-wind': { url: driveWindUrl, aspect: 16 / 9, boxes: { car } },
} as const;
