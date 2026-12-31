// The order the grid last drew its tiles in, in this page load, so the camera screen's number keys open the camera
// the person saw under that number. Kept in memory only: a camera opened by its address before the grid was drawn
// has none, and the keys then follow the order the grid would draw.

let drawn: readonly string[] | null = null;

/** The grid has drawn its tiles in this order (camera IDs, first tile first). */
export function gridDrawn(ids: readonly string[]) {
  drawn = [...ids];
}

/** The order the grid last drew its tiles in during this page load, or null when it has not been drawn. */
export function lastGridOrder(): readonly string[] | null {
  return drawn;
}
