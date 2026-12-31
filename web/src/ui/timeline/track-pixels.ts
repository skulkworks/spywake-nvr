/**
 * Placing the track's lines and fills on whole device pixels, so they stay sharp at 1×, 2× and 3×.
 * Every function takes CSS pixels and the device pixel ratio and returns whole device pixels.
 */

/** A run of whole device pixels: the first one and how many. */
export interface DeviceRun {
  readonly start: number;
  readonly size: number;
}

/**
 * Width of a hairline (ticks, midnight lines, the well's rim, a gap's dashes): one device pixel at 1× and 2×,
 * two at 3×. About half a CSS pixel on a dense screen and never less than one device pixel.
 */
export function hairlineDevicePx(dpr: number): number {
  return Math.max(1, Math.round(dpr / 2));
}

/** Width in device pixels of a line drawn `cssWidth` wide: whole pixels, at least one. */
export function lineDevicePx(cssWidth: number, dpr: number): number {
  return Math.max(1, Math.round(cssWidth * dpr));
}

/** The device pixels a line `devicePx` wide covers when centred on CSS position `css`. */
export function snapLine(css: number, devicePx: number, dpr: number): DeviceRun {
  // `+ 0` turns a rounded -0 into 0.
  return { start: Math.round(css * dpr - devicePx / 2) + 0, size: devicePx };
}

/**
 * The device pixels a fill from CSS position `from` to `to` covers. Edges round to the nearest device pixel, so two
 * fills that share an edge neither overlap nor leave a seam. A fill that would round to nothing keeps `minDevicePx`.
 */
export function snapSpan(from: number, to: number, dpr: number, minDevicePx = 0): DeviceRun {
  const start = Math.round(from * dpr) + 0;
  const end = Math.round(to * dpr);
  return { start, size: Math.max(minDevicePx, end - start) };
}

/**
 * The backing store size for an element `cssWidth` × `cssHeight` at ratio `dpr`. When the browser reports the
 * element's device-pixel content box and it agrees with the CSS size times the ratio to within a device pixel and a
 * half, that is used as it is (it is exact where the element sits on a fraction of a pixel, and at a browser zoom
 * such as 110% its edges can each round a different way while the ratio itself is a 32-bit float); otherwise the CSS
 * size times the ratio, rounded. (An emulated ratio, as in a test browser, changes the ratio but not the device-pixel
 * box, and is off by the whole width.)
 */
const DEVICE_BOX_TOLERANCE_PX = 1.5;

export function backingStoreSize(
  cssWidth: number,
  cssHeight: number,
  dpr: number,
  devicePixelBox?: { readonly width: number; readonly height: number },
): { width: number; height: number } {
  const width = Math.max(1, Math.round(cssWidth * dpr));
  const height = Math.max(1, Math.round(cssHeight * dpr));
  if (
    devicePixelBox &&
    devicePixelBox.width > 0 &&
    devicePixelBox.height > 0 &&
    Math.abs(devicePixelBox.width - cssWidth * dpr) <= DEVICE_BOX_TOLERANCE_PX &&
    Math.abs(devicePixelBox.height - cssHeight * dpr) <= DEVICE_BOX_TOLERANCE_PX
  ) {
    return { width: devicePixelBox.width, height: devicePixelBox.height };
  }
  return { width, height };
}
