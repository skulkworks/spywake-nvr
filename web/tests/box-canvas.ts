import type { Mock } from 'vitest';

/**
 * A 2D context's drawing methods for the engines' fake canvases: each box `BoxPainter` draws (its rounded rectangle,
 * the line over its halo) is reported to `box` once, as `strokeRect` would be, with its left, top, width and height in
 * canvas pixels as snapped; labels, stubs and notches are taken and dropped.
 */
export function boxDrawing(box: Mock) {
  let path: number[][] = [];
  return {
    globalAlpha: 1, lineWidth: 1, strokeStyle: '', fillStyle: '', font: '', textBaseline: '',
    setLineDash() {},
    beginPath() { path = []; },
    moveTo(x: number, y: number) { path.push([x, y]); },
    lineTo(x: number, y: number) { path.push([x, y]); },
    arcTo(x1: number, y1: number, x2: number, y2: number) { path.push([x1, y1, x2, y2]); },
    closePath() {},
    stroke(this: { strokeStyle: string }) {
      // The halo is stroked first along the same path: only the line in the class colour counts as the box.
      if (this.strokeStyle.startsWith('rgba(0, 0, 0,') || path.length < 4) return;
      const [, [right, top], [, bottom], [left]] = path;
      box(left, top, right - left, bottom - top);
    },
    fill() {},
    fillRect() {},
    fillText() {},
    measureText(text: string) { return { width: text.length * 6 }; },
  };
}
