// The outline of a zone or mask as the editor draws it, and the server's checks on it,
// run here as the person draws so Save is never offered for something the server would refuse. The checks follow
// `sw_geom::Polygon::new` and `sw_control::policy::clean_polygon` step for step: coordinates as `f32`, consecutive
// repeats and a closing point equal to the first dropped, then 3 to 64 points inside [0, 1], no two edges that aren't
// neighbours crossing or touching, and an area of at least 0.0001. The server's answer is still the authority.
import type { Point } from '../../lib/sw/api';

const MIN_POINTS = 3;
export const MAX_POINTS = 64;
const MIN_AREA = 0.0001;
/** At most this many zones, and as many masks, on one camera. */
export const MAX_PER_CAMERA = 32;

/** A coordinate as the editor keeps it: inside [0, 1], to five decimals (a fifth of a pixel at 4K). */
export function coordinate(value: number): number {
  const clamped = Math.min(1, Math.max(0, Number.isFinite(value) ? value : 0));
  return Math.round(clamped * 100_000) / 100_000;
}

export function point(x: number, y: number): Point {
  return { x: coordinate(x), y: coordinate(y) };
}

const f32 = (p: Point) => ({ x: Math.fround(p.x), y: Math.fround(p.y) });
const sameF32 = (a: Point, b: Point) => Math.fround(a.x) === Math.fround(b.x) && Math.fround(a.y) === Math.fround(b.y);

/** The points as the server keeps them: a point equal to the one before it dropped, and a closing point equal to the first. */
export function cleaned(points: readonly Point[]): Point[] {
  const kept: Point[] = [];
  for (const p of points) {
    if (!kept.length || !sameF32(kept[kept.length - 1], p)) kept.push(p);
  }
  if (kept.length > 1 && sameF32(kept[kept.length - 1], kept[0])) kept.pop();
  return kept;
}

/** The edges of a closed outline, as index pairs: 0–1, 1–2, …, last–0. */
export function edges(count: number): [number, number][] {
  return Array.from({ length: count }, (_, i) => [i, (i + 1) % count] as [number, number]);
}

/** The outline's area as a fraction of the picture (the shoelace formula, as the server works it out). */
export function area(points: readonly Point[]): number {
  let sum = 0;
  const ps = points.map(f32);
  for (const [i, j] of edges(ps.length)) sum += ps[i].x * ps[j].y - ps[j].x * ps[i].y;
  return Math.fround(Math.abs(sum) * 0.5);
}

const orient = (a: Point, b: Point, c: Point) => (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
const onBox = (a: Point, b: Point, p: Point) =>
  p.x >= Math.min(a.x, b.x) && p.x <= Math.max(a.x, b.x) && p.y >= Math.min(a.y, b.y) && p.y <= Math.max(a.y, b.y);

/** Whether segments a–b and c–d cross or touch. */
function intersect(a: Point, b: Point, c: Point, d: Point): boolean {
  const d1 = orient(a, b, c);
  const d2 = orient(a, b, d);
  const d3 = orient(c, d, a);
  const d4 = orient(c, d, b);
  if (((d1 > 0 && d2 < 0) || (d1 < 0 && d2 > 0)) && ((d3 > 0 && d4 < 0) || (d3 < 0 && d4 > 0))) return true;
  return (d1 === 0 && onBox(a, b, c)) || (d2 === 0 && onBox(a, b, d)) || (d3 === 0 && onBox(c, d, a)) || (d4 === 0 && onBox(c, d, b));
}

/**
 * The edges (by their first point's index in `points`) that cross or touch an edge that isn't their neighbour, in a
 * closed outline: empty when it doesn't cross itself. The same pairs the server tries.
 */
export function crossingEdges(points: readonly Point[]): number[] {
  const ps = points.map(f32);
  const n = ps.length;
  const crossing = new Set<number>();
  for (let i = 0; i < n; i++) {
    const end = i === 0 ? n - 1 : n;
    for (let j = i + 2; j < end; j++) {
      if (intersect(ps[i], ps[(i + 1) % n], ps[j], ps[(j + 1) % n])) {
        crossing.add(i);
        crossing.add(j);
      }
    }
  }
  return [...crossing].sort((a, b) => a - b);
}

/**
 * The drawn edges to mark as crossing (each by its first point's index in `points`), found on the cleaned outline
 * the check uses and the server keeps, so a repeated point never marks an outline the server would take. A cleaned
 * edge is drawn from the last of its first point's repeats.
 */
export function crossingMarks(points: readonly Point[]): number[] {
  const last: number[] = [];
  points.forEach((p, index) => {
    if (last.length && sameF32(points[last[last.length - 1]], p)) last[last.length - 1] = index;
    else last.push(index);
  });
  if (last.length > 1 && sameF32(points[last[last.length - 1]], points[last[0]])) last.pop();
  return crossingEdges(last.map((index) => points[index])).map((edge) => last[edge]).sort((a, b) => a - b);
}

/** What keeps an outline from being saved, in the order the server checks it; null when it can be saved. */
type OutlineProblem = 'open' | 'too-few' | 'too-many' | 'outside' | 'crossing' | 'too-small';

export function outlineProblem(points: readonly Point[], closed: boolean): OutlineProblem | null {
  if (!closed) return 'open';
  const kept = cleaned(points);
  if (kept.length < MIN_POINTS) return 'too-few';
  if (kept.length > MAX_POINTS) return 'too-many';
  if (kept.some((p) => !(p.x >= 0 && p.x <= 1 && p.y >= 0 && p.y <= 1))) return 'outside';
  if (crossingEdges(kept).length) return 'crossing';
  if (area(kept) < Math.fround(MIN_AREA)) return 'too-small';
  return null;
}

/** The words under the picture for each problem (an open outline's are the editor's instructions instead). */
export const OUTLINE_WORDS: Readonly<Record<Exclude<OutlineProblem, 'open'>, string>> = {
  'too-few': 'An outline needs at least 3 points. Add more on the picture.',
  'too-many': `An outline can have at most ${MAX_POINTS} points. Remove some.`,
  outside: 'Every point has to be inside the picture.',
  crossing: 'Its edges cross where they’re marked. Move a point so the outline doesn’t cross itself.',
  'too-small': 'It’s too small to use. Make it larger.',
};

/**
 * A character the server refuses in a name (`is_unprintable_display_char` in `sw-control`'s `local.rs`): a control
 * character, or one that is invisible, separates lines or paragraphs, or changes the text's direction.
 */
function unprintable(c: string): boolean {
  const code = c.codePointAt(0)!;
  return code <= 0x1f || (code >= 0x7f && code <= 0x9f)
    || code === 0xad || code === 0x61c || code === 0x180e
    || (code >= 0x200b && code <= 0x200f) || (code >= 0x2028 && code <= 0x202e) || (code >= 0x2060 && code <= 0x206f)
    || code === 0xfeff;
}

/**
 * A name as the server keeps it (trimmed), and why it can't be saved: an invisible or control character anywhere
 * (checked before trimming, as the server checks it), empty, too long, or taken on this camera.
 */
export function nameProblem(name: string, others: readonly string[], kind: 'zone' | 'mask'): string | null {
  if ([...name].some(unprintable)) return 'Names can’t contain invisible or control characters.';
  const trimmed = name.trim();
  if (!trimmed) return `Give the ${kind} a name.`;
  if ([...trimmed].length > 64) return 'A name can be at most 64 characters.';
  if (others.some((other) => other.trim() === trimmed)) return `Another ${kind} on this camera is called “${trimmed}”. Choose another name.`;
  return null;
}

/** The middle of each edge of an outline: where a point can be added. For an open outline, only between its points. */
export function midpoints(points: readonly Point[], closed: boolean): { readonly after: number; readonly at: Point }[] {
  const pairs = closed && points.length >= 3 ? edges(points.length) : edges(points.length).slice(0, Math.max(0, points.length - 1));
  return pairs.map(([i, j]) => ({ after: i, at: point((points[i].x + points[j].x) / 2, (points[i].y + points[j].y) / 2) }));
}

/** `points` with `p` added after index `after` (at the end when `after` is the last point). */
export function insertAfter(points: readonly Point[], after: number, p: Point): Point[] {
  return [...points.slice(0, after + 1), p, ...points.slice(after + 1)];
}

/** `points` with the point at `index` moved to `to`, kept inside the picture. */
export function movePoint(points: readonly Point[], index: number, to: Point): Point[] {
  return points.map((p, i) => (i === index ? point(to.x, to.y) : p));
}

/**
 * `points` moved together by (dx, dy), as far as the outline stays inside the picture: an outline at an edge stops
 * there instead of changing.
 */
export function moveAll(points: readonly Point[], dx: number, dy: number): Point[] {
  if (!points.length) return [...points];
  const xs = points.map((p) => p.x);
  const ys = points.map((p) => p.y);
  const x = Math.min(Math.max(dx, -Math.min(...xs)), 1 - Math.max(...xs));
  const y = Math.min(Math.max(dy, -Math.min(...ys)), 1 - Math.max(...ys));
  return points.map((p) => point(p.x + x, p.y + y));
}

/** Whether `p` is inside the outline (ray casting; on an edge counts as inside). */
export function inside(points: readonly Point[], p: Point): boolean {
  let within = false;
  for (const [i, j] of edges(points.length)) {
    const a = points[i];
    const b = points[j];
    if ((a.y > p.y) !== (b.y > p.y)) {
      const x = a.x + ((p.y - a.y) * (b.x - a.x)) / (b.y - a.y);
      if (p.x < x) within = !within;
    }
  }
  return within;
}
