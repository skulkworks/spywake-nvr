import { expect, it } from 'vitest';
import { PHASES, SCREENS, viewFor, type Phase, type Screen, type View } from '../src/ui/session-view';

// Typed as a full record: a phase or screen added without a row here fails the type check in the build.
const EXPECTED: Record<Phase, Record<Screen, View>> = {
  loading: { grid: 'brand', 'sign-in': 'brand', camera: 'brand', events: 'brand', settings: 'brand', 'not-found': 'brand' },
  unreachable: { grid: 'retry', 'sign-in': 'retry', camera: 'retry', events: 'retry', settings: 'retry', 'not-found': 'retry' },
  'signed-out': { grid: 'sign-in', 'sign-in': 'sign-in', camera: 'sign-in', events: 'sign-in', settings: 'sign-in', 'not-found': 'sign-in' },
  'signed-in': { grid: 'frame', 'sign-in': 'brand', camera: 'frame', events: 'frame', settings: 'frame', 'not-found': 'frame' },
  ended: { grid: 'sheet', 'sign-in': 'sign-in', camera: 'sheet', events: 'sheet', settings: 'sheet', 'not-found': 'sheet' },
};

it('lists every phase and every screen', () => {
  expect(Object.keys(EXPECTED).sort()).toEqual([...PHASES].sort());
  for (const phase of PHASES) expect(Object.keys(EXPECTED[phase]).sort()).toEqual([...SCREENS].sort());
});

it.each(PHASES.flatMap((phase) => SCREENS.map((screen) => [phase, screen] as const)))(
  'draws something for %s on the %s screen', (phase, screen) => {
    expect(viewFor(phase, screen)).toBe(EXPECTED[phase][screen]);
  });
