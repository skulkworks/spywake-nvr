// The owner's box settings as the media worker uses them: boxes on or off, the classes
// drawn, the live hold ("Boxes exact" or "Picture soonest") and how boxes look (`BoxStyle`). The page keeps
// them per device (`ui/device-settings.ts`) and sends the whole set when one changes; one set for the worker.
import { DEFAULT_BOX_STYLE, setBoxStyle, type BoxStyle } from './box-paint';
import type { DrawnBox } from './overlays';

/** The classes drawn, by the top-level class each box's class belongs to (a species follows its parent). */
export type BoxClasses = { readonly person: boolean; readonly vehicle: boolean; readonly animal: boolean; readonly other: boolean };

export type BoxSettings = {
  /** Boxes anywhere: the B key, the Boxes button and its menu's switch. */
  readonly on: boolean;
  readonly classes: BoxClasses;
  /** "Boxes exact": live held so boxes sit on the picture; "Picture soonest": never held, boxes estimated. */
  readonly live: 'exact' | 'soonest';
  readonly style: BoxStyle;
};

export const DEFAULT_BOX_SETTINGS: BoxSettings = Object.freeze({
  on: true,
  classes: Object.freeze({ person: true, vehicle: true, animal: true, other: true }),
  live: 'exact' as const,
  style: DEFAULT_BOX_STYLE,
});

let settings: BoxSettings = DEFAULT_BOX_SETTINGS;

/** The worker's settings: replaces the whole set (and the painter's style). */
export function setBoxSettings(next: BoxSettings) {
  settings = next;
  setBoxStyle(next.style);
}

export function boxSettings(): BoxSettings { return settings; }

/** Whether a box of top-level class `parent` (0 unknown, 1 person, 2 vehicle, 3 animal) is drawn. */
export function classShown(parent: number, classes: BoxClasses = settings.classes): boolean {
  return parent === 1 ? classes.person : parent === 2 ? classes.vehicle : parent === 3 ? classes.animal : classes.other;
}

/** Whether any box can be drawn: boxes on and at least one class chosen. */
export function anyBoxes(value: BoxSettings = settings): boolean {
  const { person, vehicle, animal, other } = value.classes;
  return value.on && (person || vehicle || animal || other);
}

/** The boxes to draw of those a picture has: none with boxes off, else those of the classes chosen. */
export function shownBoxes(boxes: readonly DrawnBox[], value: BoxSettings = settings): readonly DrawnBox[] {
  if (!value.on) return [];
  const { classes } = value;
  if (classes.person && classes.vehicle && classes.animal && classes.other) return boxes;
  return boxes.filter((box) => box.eventRegion ? true : classShown(box.parent, classes));
}
