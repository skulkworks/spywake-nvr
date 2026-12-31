// The kinds of vehicle behind a Vehicles count, in words: "9 cars, 3 trucks, 2 cyclists". From the `by_type` counts of
// GET /activity/days and GET /activity. Plain TypeScript, no Svelte or DOM.
import type { ActivityDay } from '../../lib/sw/api';
import type { LocalDayKey } from '../timeline/timezone';
import { countsAsVehicle, topClass, type ClassParents } from './filter';

/** `by_type` as the server gives it: counts per class code, absent from a server that doesn't count by type. */
export type TypeCounts = Readonly<Record<string, number>> | null | undefined;

const plural = (word: string) => (/(s|x|ch|sh)$/.test(word) ? `${word}es` : `${word}s`);

/**
 * The vehicles and riders in `byType`, most first: "9 cars, 3 trucks, 2 cyclists". Vehicles with no kind, or of a kind
 * the server doesn't list, come last as "other vehicles". Null when there is no kind to name. An event with a car and a
 * truck is in both numbers, so they can add up to more than the Vehicles count.
 */
export function vehicleTypesText(byType: TypeCounts, names: ReadonlyMap<number, string>, parents: ClassParents): string | null {
  const kinds: { readonly code: number; readonly name: string; readonly count: number }[] = [];
  let others = 0;
  for (const [key, count] of Object.entries(byType ?? {})) {
    const code = Number(key);
    if (!(count > 0) || !countsAsVehicle(code, parents)) continue;
    const name = topClass(code, parents) === code ? undefined : names.get(code)?.trim().toLowerCase();
    if (name) kinds.push({ code, name, count });
    else others += count;
  }
  if (!kinds.length) return null;
  kinds.sort((a, b) => b.count - a.count || a.code - b.code);
  const words = kinds.map(({ name, count }) => `${count} ${count === 1 ? name : plural(name)}`);
  if (others) words.push(`${others} other ${others === 1 ? 'vehicle' : 'vehicles'}`);
  return words.join(', ');
}

/** "14 vehicles: 9 cars, 3 trucks, 2 cyclists", or null when there are none or no kind to name. */
export function vehiclesText(counts: { readonly by_class: Readonly<Record<string, number>>; readonly by_type?: TypeCounts }, names: ReadonlyMap<number, string>, parents: ClassParents): string | null {
  const count = counts.by_class['2'] ?? 0;
  const types = vehicleTypesText(counts.by_type, names, parents);
  return count > 0 && types ? `${count} ${count === 1 ? 'vehicle' : 'vehicles'}: ${types}` : null;
}

/** The counts per class and per type over `days`, or null while any of them is loading. */
export function classTotals(
  days: readonly LocalDayKey[],
  counts: ReadonlyMap<LocalDayKey, Pick<ActivityDay, 'by_class' | 'by_type'>>,
): { readonly by_class: Record<string, number>; readonly by_type: Record<string, number> } | null {
  const total = { by_class: {} as Record<string, number>, by_type: {} as Record<string, number> };
  for (const day of days) {
    const count = counts.get(day);
    if (!count) return null;
    for (const field of ['by_class', 'by_type'] as const) {
      for (const [code, n] of Object.entries(count[field] ?? {})) total[field][code] = (total[field][code] ?? 0) + n;
    }
  }
  return total;
}
