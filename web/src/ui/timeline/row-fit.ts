// The two rows over the timelines that hold more words than a phone has room for: the camera dock's first row, and the
// all-cameras header. Each gives things up in a set order, by what is measured in it (`bar-fit.ts`).
import { fitBar } from '../bar-fit';
import { focusShown } from './popover';

/** What the dock's first row gives up on a narrow dock, first to last. */
export const DOCK_ROW_STEPS = [
  /** ‹ and ›: the day button opens the calendar. */
  'day-steps',
  /** Closer together. */
  'tight',
  /** Go live's dot. */
  'dot',
  /** The "min" of a span with hours. */
  'minutes',
  /** The time a size smaller. */
  'time',
  /** The weekday before a date. */
  'weekday',
  /** The count on Go live, which the events list has too. */
  'badge',
] as const;

/** What the all-cameras header gives up, first to last. The span label stays, so the zoom is always one press away. */
export const HEAD_STEPS = [
  /** The hours covered. */
  'range',
  /** The legend goes behind its ⓘ. */
  'legend',
  /** The slider with its − and +. */
  'slide',
  /** Now, while Go live is there: it brings the hours up to now back as well. */
  'now',
  /** Closer together, the day without its picture. */
  'tight',
  'title',
  /** The weekday before a date, and the "min" of a span with hours. */
  'words',
  'info',
  /** The day is its picture alone, then nothing. */
  'day-word',
  'day',
] as const;

/** Whether a part of `row` ends past it, by more than the pixel that rounding can give, or one in `cut` is cut short. */
function pastRow(row: HTMLElement, cut: string): boolean {
  const end = row.getBoundingClientRect().right + 1;
  return [...row.children].some((part) => part.getBoundingClientRect().right > end || (part.matches(cut) && part.scrollWidth > part.clientWidth + 1));
}

/**
 * Keeps `row` fitted until the returned function is called. `text`: an empty element in it as large as its words. Parts
 * keep their own width (`flex: none`), so what is too much runs past the row's end; one that may be cut short to fit
 * is named by `cut`. `onfit` is given what the row's `data-fit` has. A focused control that goes gives the focus to the row's first one.
 */
export function fitRow(row: HTMLElement, text: HTMLElement, steps: readonly string[], onfit: (steps: string) => void, cut = ':not(*)'): () => void {
  return fitBar(row, text, (given) => {
    onfit(given);
    const focused = document.activeElement;
    if (focused && row.contains(focused) && focused.getClientRects().length === 0) focusShown(row);
  }, { steps, over: () => pastRow(row, cut) });
}
