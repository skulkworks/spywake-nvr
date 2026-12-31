/**
 * A zoomed picture's draw read back as the part of the picture it shows: `[frame, sx, sy, sw, sh, 0, 0, width, height]`
 * for a canvas of `width` × `height`. `paint` draws the whole picture scaled and moved so that part fills the canvas
 * (WebKit ignores a VideoFrame's source rectangle), so the part is worked back from where it put the picture.
 */
export function asCrop(call: readonly unknown[], width: number, height: number): [VideoFrame, ...number[]] {
  const [frame, dx, dy, dw, dh] = call as [VideoFrame, number, number, number, number];
  const fw = frame.displayWidth, fh = frame.displayHeight;
  const tidy = (v: number) => { const r = Math.round(v * 1e6) / 1e6; return r === 0 ? 0 : r; };
  return [frame, tidy(-dx * fw / dw), tidy(-dy * fh / dh), tidy(width * fw / dw), tidy(height * fh / dh), 0, 0, width, height];
}
