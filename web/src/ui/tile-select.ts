// A mouse drag over a grid tile selects the part of its picture the camera opens zoomed to, as in the Mac app
// (`GridTilePart.swift`). No DOM here: the tile gives it the pointer in its own CSS pixels and where its picture is.
import type { PictureView } from '../lib/sw/decoder';
import type { GesturePointer } from './picture-gestures';
import { SELECT_START_PX, selectionBetween, type BoxRect, type Selection } from './picture-zoom';
import { partBox, type PictureBox } from './tile-picture';

/** Where a tile's picture is: the whole picture's box, and the part of it in view (null for all of it). */
export type TilePicture = { readonly picture: PictureBox; readonly part: PictureView | null };

export class TileSelect {
  private press: { readonly id: number; readonly x: number; readonly y: number; escaped: boolean } | null = null;
  private dragged = false;

  /** A pointer went down on the tile: true for a mouse's main button, which may start a drag. A finger scrolls the grid. */
  down(p: GesturePointer): boolean {
    this.dragged = false;
    this.press = p.kind === 'mouse' && p.button === 0 && !p.secondary ? { id: p.id, x: p.x, y: p.y, escaped: false } : null;
    return this.press !== null;
  }

  /** The selection to draw, in CSS pixels of the tile; null for none. */
  move(p: GesturePointer, { picture, part }: TilePicture): Selection | null {
    const press = this.press;
    if (!press || press.id !== p.id || press.escaped) return null;
    const shown = partBox(picture, part);
    const start = { x: press.x - shown.left, y: press.y - shown.top };
    if (start.x < 0 || start.y < 0 || start.x > shown.width || start.y > shown.height) return null;
    const drawn = selectionBetween(start, { x: p.x - shown.left, y: p.y - shown.top }, shown.width, shown.height);
    return drawn && { ...drawn, left: shown.left + drawn.left, top: shown.top + drawn.top };
  }

  /** The button let go: the part selected, as fractions of the whole picture, or null for none. */
  up(p: GesturePointer, at: TilePicture): BoxRect | null {
    const press = this.press;
    if (!press || press.id !== p.id) return null;
    const drawn = this.move(p, at);
    this.press = null;
    // Let go this close to the press it is still a click, whose pointer slipped a little.
    this.dragged = press.escaped || Math.hypot(p.x - press.x, p.y - press.y) > SELECT_START_PX;
    if (!drawn) return null;
    const { left, top, width, height } = at.picture;
    return {
      x0: (drawn.left - left) / width, y0: (drawn.top - top) / height,
      x1: (drawn.left + drawn.width - left) / width, y1: (drawn.top + drawn.height - top) / height,
    };
  }

  /** Esc while the button is down: nothing is selected and the camera does not open. False with no press under way. */
  escape(): boolean {
    if (!this.press || this.press.escaped) return false;
    this.press.escaped = true;
    return true;
  }

  /** The press is over with nothing done (the pointer taken away, Arrange). */
  cancel(): void {
    this.press = null;
  }

  /** Whether the click just made is the end of a drag, which opens nothing. A click from a key (`detail` 0) never is. */
  swallows(click: { readonly detail: number }): boolean {
    return this.dragged && click.detail > 0;
  }
}
