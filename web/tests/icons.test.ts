// The web client and the apps had different icons for the same buttons. Which icon each button has in each client is in one list, which the apps' `IconTests` reads too.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { stateBadge } from '../src/ui/camera-overlay';
import { fullScreenButton, ICONS } from '../src/ui/grid-icons';

type Button = { button: string; web: keyof typeof ICONS; webFile: string; image?: string };
type FullScreen = { full: boolean; label: string; web: keyof typeof ICONS; arrows: string[] };
type StateBadge = { state: string; recorded: boolean; phoneUpright: boolean; badge: string };
const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');
const shared = JSON.parse(read('../../shared-fixtures/icons.json')) as { buttons: Button[]; fullScreen: FullScreen[]; stateBadges: StateBadge[] };

/** The corner points of each line in a path of straight lines. */
function lines(path: string): [number, number][][] {
  return path.split('M').slice(1).map((line) => {
    const points: [number, number][] = [];
    for (const [, command, text] of `L${line}`.matchAll(/([LlHhVv ])([^LlHhVv ]*(?: ?[^LlHhVv ]*)?)/g)) {
      const [a = 0, b = 0] = (text.match(/-?\d*\.?\d+/g) ?? []).map(Number);
      const [x, y] = points.at(-1) ?? [0, 0];
      points.push(command === 'L' ? [a, b] : command === 'l' ? [x + a, y + b] : command === 'h' ? [x + a, y] : command === 'v' ? [x, y + a] : [a, b]);
    }
    return points;
  });
}

const place = (x: number, y: number) => `${y < 0 ? 'up' : 'down'}-${x < 0 ? 'left' : 'right'}`;

describe('the icons both clients share', () => {
  it.each(shared.buttons)('$button', ({ web, webFile }) => {
    expect(ICONS[web]).toBeTruthy();
    expect(read(`../src/ui/${webFile}`)).toContain(`ICONS.${web}`);
  });

  it('has short lines in the right-hand part of the side panel', () => {
    const divider = Number(/M([\d.]+) 3\.3v13\.4/.exec(ICONS.sidePanel)![1]);
    const marks = [...ICONS.sidePanel.matchAll(/M([\d.]+) [\d.]+h[\d.]+(?=M|$)/g)].map((match) => Number(match[1]));
    expect(marks).toHaveLength(3);
    for (const x of marks) expect(x).toBeGreaterThan(divider);
  });
});

describe('the full screen button', () => {
  it.each(shared.fullScreen)('says “$label” and points $arrows', ({ full, label, web, arrows }) => {
    expect(fullScreenButton(full)).toEqual({ label, icon: ICONS[web] });
    const heads = lines(ICONS[web]).filter((line) => line.length === 3).map(([from, tip, to]) => ({
      points: place(tip![0] - (from![0] + to![0]) / 2, tip![1] - (from![1] + to![1]) / 2), at: place(tip![0] - 10, tip![1] - 10),
    }));
    // The one in the upper left first, in both.
    expect(heads).toEqual([{ points: arrows[0], at: 'up-left' }, { points: arrows[1], at: 'down-right' }]);
  });
});

// Its words wrapped far below the camera's name on a phone, so there it is an icon while live.
describe("the state over a camera's picture", () => {
  it.each(shared.stateBadges)('$state, on a phone held upright: $phoneUpright', ({ state, recorded, phoneUpright, badge }) => {
    expect(stateBadge(state, recorded, phoneUpright)).toBe(badge);
  });
});
