// The room in a bar (the grid's tools, and the row over a camera's picture): the bar gives things up one at a time, in this order,
// until what is left fits between its edges. What fits depends on the words in it, the size of its targets (44 px on
// touch) and the window, so it is measured, never read from the window's width.

/** What the bar gives up, first to last. The bar's `data-fit` holds those given up now; its styles do the rest. */
export const BAR_STEPS = [
  /** "4 playing" in the totals. */
  'playing',
  /** The totals. */
  'totals',
  /** The brand's word. */
  'brand',
  /** The word beside Home and Away's icon. */
  'mode',
  /** The tools but for the timeline and Arrange go in Grid options. */
  'menu',
  /** The date before a recorded time; on a phone held upright it is cut short. */
  'day',
  /** Today's count on Events. */
  'count',
  /** The link pill's words: a dot in its colour. */
  'pill',
  /** Arrange goes in Grid options too, then the timeline. */
  'arrange',
  'timeline',
  /** The brand altogether: the Cameras tab goes home too. */
  'ship',
] as const;

/** The first steps, as `data-fit` has them, after which nothing is over: from `from` on, or all when nothing helps. */
export function stepsNeeded(over: (steps: string) => boolean, from = 0, all: readonly string[] = BAR_STEPS): number {
  for (let count = from; count < all.length; count++) if (!over(all.slice(0, count).join(' '))) return count;
  return all.length;
}

/** Whether what is in `part` runs past it: by more than a pixel, which rounding alone can give at a browser's zoom. */
export const runsOver = (part: { readonly scrollWidth: number; readonly clientWidth: number }) => part.scrollWidth > part.clientWidth + 1;

/** Whether any of `parts` ends past the room inside `bar`, by more than that pixel. */
export function endsPast(bar: HTMLElement, parts: Iterable<Element>): boolean {
  const edge = bar.getBoundingClientRect().right - parseFloat(getComputedStyle(bar).paddingRight) + 1;
  return [...parts].some((part) => part.getBoundingClientRect().right > edge);
}

/** Whether the totals, whose figures tick, would push the tabs out of the middle of the window. */
function totalsPush(bar: HTMLElement): boolean {
  const tabs = bar.querySelector('nav')?.getBoundingClientRect(), whole = bar.getBoundingClientRect();
  if (!tabs?.width || !bar.querySelector('.grid-totals')?.getClientRects().length) return false;
  return Math.abs(tabs.left + tabs.right - whole.left - whole.right) > 2;
}

/** The top bar: what is in it, the grid's state and its time, whose date is cut short on a phone. */
const topBarOver = (bar: HTMLElement) => totalsPush(bar) || endsPast(bar, bar.querySelectorAll('.side, .side > *, nav')) || [...bar.querySelectorAll('.grid-state, .grid-state time')].some(runsOver);

/**
 * Keeps `bar` fitted: when its width, what is in it or the size of its text (`text`, an element in it as large as its
 * words) changes, before the change is painted. A figure or a clock that ticks only ever gives up more, so nothing
 * comes and goes with the width of a digit. `onfit` has the steps taken, whenever the bar may have moved. A bar with
 * no width (hidden, or a window closed up) is left as it was until it has one. Another bar than the top one has its own
 * `steps` and says itself when it is `over`.
 */
export function fitBar(
  bar: HTMLElement,
  text: Element,
  onfit: (steps: string) => void,
  { steps: all = BAR_STEPS, over: isOver = topBarOver }: { readonly steps?: readonly string[]; readonly over?: (bar: HTMLElement) => boolean } = {},
): () => void {
  let count = 0;
  const over = (steps: string) => {
    if (bar.dataset.fit !== steps) bar.dataset.fit = steps;
    return isOver(bar);
  };
  const fit = (from: number) => {
    if (bar.clientWidth === 0) return;
    const before = count;
    count = stepsNeeded(over, from, all);
    const steps = all.slice(0, count).join(' ');
    bar.dataset.fit = steps;
    if (from === 0 || count !== before) onfit(steps);
  };
  const tickOf = (record: MutationRecord) => (record.type === 'characterData' ? record.target.parentElement?.closest('[data-ticks]') : null);
  const changes = new MutationObserver((records) => {
    const ticks = records.map(tickOf);
    if (!ticks.every(Boolean)) fit(0);
    else if (ticks.some((tick) => tick!.getClientRects().length > 0)) fit(count);
  });
  changes.observe(bar, { subtree: true, childList: true, characterData: true });
  const size = new ResizeObserver(() => fit(0));
  size.observe(bar);
  size.observe(text);
  return () => { changes.disconnect(); size.disconnect(); };
}
