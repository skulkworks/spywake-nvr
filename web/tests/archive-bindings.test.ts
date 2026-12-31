import { expect, it } from 'vitest';
import { acrossBinding, bindingAt } from '../src/lib/sw/archive-bindings';

it('cuts a range into intervals from its start, exact at times of the server’s size', () => {
  expect(bindingAt({ start_us: 5, end_us: 42 }, 10, 15)).toEqual({ start_us: 15, end_us: 25 });
  expect(bindingAt({ start_us: 5, end_us: 42 }, 10, 41)).toEqual({ start_us: 35, end_us: 42 });
  const start_us = 1_800_000_000_000_001, week = 604_800_000_000;
  expect(bindingAt({ start_us, end_us: start_us + 3 * week }, week, start_us + 2 * week - 1)).toEqual({ start_us: start_us + week, end_us: start_us + 2 * week });
});

it('respects the exclusive end and skips empty intervals in both directions', () => {
  const binding = { start_us: 10, end_us: 20 };
  const sparse = [{ start_us: 0, end_us: 5 }, { start_us: 16, end_us: 19 }, { start_us: 33, end_us: 40 }];
  expect(acrossBinding(binding, sparse, 'forward')).toBe(33);
  expect(acrossBinding(binding, sparse, 'backward')).toBe(4);
  expect(acrossBinding(binding, [{ start_us: 0, end_us: 30 }], 'forward')).toBe(20);
  expect(acrossBinding(binding, [{ start_us: 16, end_us: 19 }], 'forward')).toBeUndefined();
});
