// Events that weren't found live but by a look again at the kept video (`found_later`, capability analysis.reruns.v1): the line an event's details have for it, the same in the apps (FoundLater.swift; both read shared-fixtures/found-later.json). Plain TypeScript.
import type { FoundLater } from '../../lib/sw/api';
import { zonedParts } from '../timeline/timezone';

const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
/** What comes after a model's family in its name: "rf-detr-medium" is the RF-DETR Medium. */
const SIZES = new Set(['nano', 'small', 'medium', 'large', 'xlarge', 'base', 'n', 's', 'm', 'l', 'x']);

/** The name of the model `key` (`name@version`) is a package of, as people read it. One for the Neural Engine is the same model. */
export function modelTitle(key: string): string {
  const words = key.split('@')[0]!.replace(/-ane$/, '').split('-');
  const size = words.length > 1 && SIZES.has(words.at(-1)!) ? words.pop()! : null;
  return words.join('-').toUpperCase() + (size ? ` ${size[0]!.toUpperCase()}${size.slice(1)}` : '');
}

/** "27 December". */
export function dayAndMonth(utcUs: number, timeZone: string): string {
  const at = zonedParts(utcUs, timeZone);
  return `${at.day} ${MONTHS[at.month - 1]}`;
}

/** The line for a row's events, null when all of them were found live. */
export function foundLaterLine(events: readonly { readonly found_later?: FoundLater | null }[], timeZone: string): string | null {
  const found = events.flatMap((event) => event.found_later ?? []);
  if (!found.length) return null;
  const last = found.reduce((a, b) => (b.at_us > a.at_us ? b : a));
  return `${found.length < events.length ? 'Partly found' : 'Found'} later, on ${dayAndMonth(last.at_us, timeZone)}, by ${modelTitle(last.model)}`;
}
