import { describe, expect, it } from 'vitest';
import type { ActivityDay } from '../src/lib/sw/api';
import { classParents } from '../src/ui/events/filter';
import { classTotals, vehiclesText, vehicleTypesText } from '../src/ui/events/vehicle-types';

const CLASSES = [
  { code: 1, name: 'person', parent: null }, { code: 2, name: 'vehicle', parent: null },
  { code: 101, name: 'cyclist', parent: 1 }, { code: 102, name: 'motorcyclist', parent: 1 },
  { code: 201, name: 'car', parent: 2 }, { code: 202, name: 'bicycle', parent: 2 },
  { code: 204, name: 'bus', parent: 2 }, { code: 205, name: 'truck', parent: 2 }, { code: 302, name: 'cat', parent: 3 },
];
const names = new Map(CLASSES.map((entry) => [entry.code, entry.name]));
const parents = classParents(CLASSES);
const types = (byType: Record<string, number> | undefined) => vehicleTypesText(byType, names, parents);

describe('the kinds behind a Vehicles count', () => {
  it('names vehicles and riders, most first, and leaves people and animals out', () => {
    expect(types({ 1: 30, 302: 4, 205: 3, 201: 12, 101: 2 })).toBe('12 cars, 3 trucks, 2 cyclists');
    expect(types({ 204: 2, 201: 1, 102: 1 })).toBe('2 buses, 1 motorcyclist, 1 car');
  });

  it('puts plain vehicles and kinds it has no name for last, and says nothing with no kind to name', () => {
    expect(types({ 2: 5, 206: 1, 201: 1 })).toBe('1 car, 6 other vehicles');
    expect(types({ 2: 1, 202: 1 })).toBe('1 bicycle, 1 other vehicle');
    expect(types({ 2: 5 })).toBeNull();
    expect(types({ 1: 5 })).toBeNull();
    expect(types({})).toBeNull();
    expect(types(undefined)).toBeNull();
  });

  it('gives the Vehicles count as the total, not the sum of the kinds', () => {
    // One event with a cyclist and a bicycle, and one with a car.
    expect(vehiclesText({ by_class: { 1: 1, 2: 2 }, by_type: { 101: 1, 202: 1, 201: 1 } }, names, parents))
      .toBe('2 vehicles: 1 cyclist, 1 car, 1 bicycle');
    expect(vehiclesText({ by_class: { 2: 1 }, by_type: { 201: 1 } }, names, parents)).toBe('1 vehicle: 1 car');
    expect(vehiclesText({ by_class: { 2: 3 } }, names, parents)).toBeNull();
    expect(vehiclesText({ by_class: { 1: 3 }, by_type: { 1: 3 } }, names, parents)).toBeNull();
  });

  it('adds the days together once every day is in', () => {
    const counts = new Map<string, Pick<ActivityDay, 'by_class' | 'by_type'>>([
      ['2026-12-15', { by_class: { 2: 3 }, by_type: { 201: 2, 205: 1 } }],
      ['2026-12-14', { by_class: { 1: 1, 2: 1 }, by_type: { 101: 1 } }],
      ['2026-12-13', { by_class: { 2: 1 } }],
    ]);
    expect(classTotals(['2026-12-15', '2026-12-14', '2026-12-13'], counts))
      .toEqual({ by_class: { 1: 1, 2: 5 }, by_type: { 101: 1, 201: 2, 205: 1 } });
    expect(classTotals(['2026-12-15', '2026-12-12'], counts)).toBeNull();
  });
});
