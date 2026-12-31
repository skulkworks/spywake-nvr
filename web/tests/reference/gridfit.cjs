/* Grid arrangement, written a second time and more simply: the tests hold web/src/ui/grid to it.

   Two modes:
   - Fit all (no layout set on this device): every camera at once, as large as possible, never cropped. Rows may hold
     different counts (3, 3, 4 for ten). Shorter rows go first and their tiles grow into spare height, so the top
     rows are the larger ones. Below the minimum tile size the grid scrolls instead (scrollFallback).
   - Device layout: the person's column count and per-camera spans (2×2, 1×2 ...), packed first-fit, spanned tiles first. Cells shrink to fit the height down to the minimum, then the grid scrolls. A narrow
     window drops columns and clamps spans without editing anything.

   All sizes are CSS pixels. Tiles come back as {i, x, y, w, h, cs, rs} with i the index into the order given. */
(function (root) {
  'use strict';
  const ASPECT = 16 / 9;  // the camera picture; tiles in fit-all always have it
  const GAP = 2;          // --sw-grid-gap
  const MIN_W = 160;      // smallest tile width before the grid scrolls (90 px tall at 16:9)
  const MAX_SPAN = 3;     // largest span in either direction
  const MAX_COLS = 6;     // largest column count the owner can pick

  /* ---------- Fit all ---------- */

  /** Near-even row counts for n tiles in r rows, shorter rows first: n=10, r=3 → [3, 3, 4]. */
  function rowCounts(n, r) {
    const base = Math.floor(n / r), extra = n % r;
    return Array.from({ length: r }, (_, k) => (k < r - extra ? base : base + 1));
  }

  /** One candidate: all rows start at the largest common height that fits, then the shorter rows take any spare
      height up to the full width (so they stay on top). If they cannot grow, the shorter row goes last.
      Returns null when a row would be empty. */
  function candidate(n, r, W, H, gap) {
    const counts = rowCounts(n, r);
    if (counts[0] === 0) return null;
    const cap = (k) => (W - (k - 1) * gap) / (k * ASPECT); // tallest row of k tiles that fits the width
    const room = H - (r - 1) * gap;
    const h0 = Math.min(...counts.map(cap), room / r);
    if (h0 <= 0) return null;
    const heights = counts.map(() => h0);
    let spare = room - h0 * r;
    const shortRows = counts.map((k, j) => j).filter((j) => counts[j] === counts[0] && counts[0] !== counts[r - 1]);
    if (spare > 0.5 && shortRows.length) {
      const grow = Math.min(cap(counts[0]) - h0, spare / shortRows.length);
      shortRows.forEach((j) => { heights[j] += grow; });
      spare -= grow * shortRows.length;
    }
    // when the shorter rows could not grow, every tile is the same size: put the full rows first, in reading order
    if (heights.every((h) => Math.abs(h - h0) < 0.5)) counts.reverse();
    const tiles = [];
    let i = 0, y = 0;
    const total = heights.reduce((s, h) => s + h, 0) + (r - 1) * gap;
    const rowWidths = counts.map((k, j) => k * heights[j] * ASPECT + (k - 1) * gap);
    const width = Math.max(...rowWidths);
    counts.forEach((k, j) => {
      const h = heights[j], w = h * ASPECT;
      let x = (width - rowWidths[j]) / 2;
      for (let c = 0; c < k; c++) { tiles.push({ i: i++, x, y, w, h, cs: 1, rs: 1 }); x += w + gap; }
      y += h + gap;
    });
    const area = tiles.reduce((s, t) => s + t.w * t.h, 0);
    return { mode: 'fit', rows: counts, tiles, width, height: total, smallest: h0 * ASPECT, largest: Math.max(...heights) * ASPECT, area };
  }

  /** Fit all: the arrangement with the most picture area on screen, every tile at least MIN_W wide.
      Ties within 1 % of area go to the larger smallest tile. Falls back to a scrolling grid below MIN_W. */
  function fitAll(n, W, H, o = {}) {
    const gap = o.gap ?? GAP, minW = o.minW ?? MIN_W;
    if (n <= 0) return { mode: 'fit', rows: [], tiles: [], width: 0, height: 0, smallest: 0, largest: 0, area: 0 };
    let best = null;
    for (let r = 1; r <= n; r++) {
      const c = candidate(n, r, W, H, gap);
      if (!c || c.smallest < minW) continue;
      if (!best || c.area > best.area * 1.01 || (c.area > best.area * 0.99 && c.smallest > best.smallest)) best = c;
    }
    return best || scrollFallback(n, W, { gap, minW }, H);
  }

  /** Below the minimum: equal columns, as many as fit at MIN_W or wider, full width, the page scrolls. A tile is
      never taller than the window (H), so one column in a short window is narrower than the width and centred. */
  function scrollFallback(n, W, o = {}, H = Infinity) {
    const gap = o.gap ?? GAP, minW = o.minW ?? MIN_W;
    const cols = Math.max(1, Math.min(n, Math.floor((W + gap) / (minW + gap))));
    const w = Math.max(minW, Math.min((W - (cols - 1) * gap) / cols, H * ASPECT)), h = w / ASPECT;
    const width = cols * w + (cols - 1) * gap;
    const tiles = Array.from({ length: n }, (_, i) => ({ i, x: (i % cols) * (w + gap), y: Math.floor(i / cols) * (h + gap), w, h, cs: 1, rs: 1 }));
    const rows = Math.ceil(n / cols);
    return { mode: 'scroll', cols, rows: Array.from({ length: rows }, (_, j) => Math.min(cols, n - j * cols)), tiles, width, height: rows * h + (rows - 1) * gap, smallest: w, largest: w, area: n * w * h };
  }

  /* ---------- Device layout with spans ---------- */

  /** Spans the owner can pick: up to 3 each way, and never more than twice as wide as tall or the reverse, so a
      spanned tile shows at least half of the picture (1×3 and 3×1 would show a third). */
  function allowedSpan(cs, rs) {
    return cs >= 1 && rs >= 1 && cs <= MAX_SPAN && rs <= MAX_SPAN && cs <= 2 * rs && rs <= 2 * cs;
  }

  /** A span made to fit the columns this window can show. In one column every tile is 1×1 (a span would only crop).
      A span wider than the columns keeps its proportions (rows scale with the columns), then
      stays inside the allowed set. */
  function clampSpan(span, cols) {
    let cs = span.cs || 1, rs = span.rs || 1;
    if (cols <= 1) return { cs: 1, rs: 1 };
    if (cs > cols) { rs = Math.max(1, Math.round((rs * cols) / cs)); cs = cols; }
    rs = Math.min(rs, MAX_SPAN, 2 * cs);
    if (cs > 2 * rs) rs = Math.ceil(cs / 2);
    return { cs, rs };
  }

  /** First-fit packing on a grid of `cols` columns: spanned tiles first in the owner's order, then the 1×1 tiles in
      order into the first free cells. Returns placements {i, c, r, cs, rs} and the number of rows used. */
  function pack(spans, cols) {
    const taken = []; // taken[row][col]
    const free = (r, c) => !(taken[r] && taken[r][c]);
    const fits = (r, c, cs, rs) => { if (c + cs > cols) return false; for (let y = r; y < r + rs; y++) for (let x = c; x < c + cs; x++) if (!free(y, x)) return false; return true; };
    const mark = (r, c, cs, rs) => { for (let y = r; y < r + rs; y++) { taken[y] = taken[y] || []; for (let x = c; x < c + cs; x++) taken[y][x] = true; } };
    const order = spans.map((s, i) => ({ i, ...clampSpan(s, cols) }));
    const first = order.filter((s) => s.cs * s.rs > 1).concat(order.filter((s) => s.cs * s.rs === 1));
    const out = [];
    for (const s of first) {
      let placed = false;
      for (let r = 0; !placed; r++) {
        for (let c = 0; c < cols && !placed; c++) if (fits(r, c, s.cs, s.rs)) { mark(r, c, s.cs, s.rs); out.push({ i: s.i, c, r, cs: s.cs, rs: s.rs }); placed = true; }
        if (r > 4 * spans.length + 8) break; // cannot happen with clamped spans; guards a bad input
      }
    }
    const rows = out.reduce((m, p) => Math.max(m, p.r + p.rs), 0);
    out.sort((a, b) => a.i - b.i);
    return { placements: out, rows };
  }

  /** Columns this window can show for a layout of `cols`: never a cell under MIN_W. */
  function effectiveCols(cols, W, o = {}) {
    const gap = o.gap ?? GAP, minW = o.minW ?? MIN_W;
    return Math.max(1, Math.min(cols, Math.floor((W + gap) / (minW + gap))));
  }

  /** The owner's layout in a window W×H: cells keep the picture's 16:9, shrink to fit the height down to MIN_W,
      and below that take the full column width (but no taller than the window) and scroll. */
  function layout(spans, cols, W, H, o = {}) {
    const gap = o.gap ?? GAP, minW = o.minW ?? MIN_W;
    const E = effectiveCols(cols, W, { gap, minW });
    const { placements, rows } = pack(spans, E);
    const full = (W - (E - 1) * gap) / E;
    const toFit = rows ? ((H - (rows - 1) * gap) / rows) * ASPECT : full;
    let cw = Math.min(full, toFit), mode = 'fit';
    if (cw < minW) { cw = Math.max(minW, Math.min(full, H * ASPECT)); mode = 'scroll'; }
    const ch = cw / ASPECT;
    const tiles = placements.map((p) => ({ i: p.i, x: p.c * (cw + gap), y: p.r * (ch + gap), w: p.cs * cw + (p.cs - 1) * gap, h: p.rs * ch + (p.rs - 1) * gap, cs: p.cs, rs: p.rs, c: p.c, r: p.r }));
    return { mode, cols: E, asked: cols, cell: { w: cw, h: ch }, rowsUsed: rows, tiles, width: E * cw + (E - 1) * gap, height: rows * ch + (rows - 1) * gap, smallest: cw };
  }

  /** The SVG viewBox showing the part of a 1600×900 picture that fills a tile of w×h, at focus fx, fy (0…1). */
  function cropView(w, h, fx = 0.5, fy = 0.5) {
    const a = w / h;
    if (Math.abs(a - ASPECT) < 0.01) return '0 0 1600 900';
    if (a < ASPECT) { const vw = 900 * a; return `${((1600 - vw) * fx).toFixed(1)} 0 ${vw.toFixed(1)} 900`; }
    const vh = 1600 / a; return `0 ${((900 - vh) * fy).toFixed(1)} 1600 ${vh.toFixed(1)}`;
  }

  const api = { ASPECT, GAP, MIN_W, MAX_SPAN, MAX_COLS, rowCounts, fitAll, scrollFallback, allowedSpan, clampSpan, pack, effectiveCols, layout, cropView };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else { root.SW = root.SW || {}; root.SW.gridfit = api; }
})(typeof window !== 'undefined' ? window : globalThis);
