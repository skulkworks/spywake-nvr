import { describe, expect, it } from 'vitest';
import { BAR_STEPS, runsOver, stepsNeeded } from '../src/ui/bar-fit';

describe('what the top bar gives up', () => {
  /** A bar 400 px wide whose content is `whole` px, each step giving back 50. */
  const bar = (whole: number) => (steps: string) => whole - 50 * steps.split(' ').filter(Boolean).length > 400;

  it('is nothing with room, and no more than it takes', () => {
    expect(stepsNeeded(bar(400))).toBe(0);
    expect(stepsNeeded(bar(401))).toBe(1);
    expect(stepsNeeded(bar(600))).toBe(4);
  });
  it('is the totals first, then the brand’s word and Home and Away’s, then the tools into Grid options, and the brand last', () => {
    expect(BAR_STEPS).toEqual(['playing', 'totals', 'brand', 'mode', 'menu', 'day', 'count', 'pill', 'arrange', 'timeline', 'ship']);
  });
  it('is everything when nothing is enough', () => expect(stepsNeeded(bar(5_000))).toBe(BAR_STEPS.length));
  it('is nothing for a pixel of rounding', () => {
    expect(runsOver({ scrollWidth: 400, clientWidth: 400 })).toBe(false);
    expect(runsOver({ scrollWidth: 401, clientWidth: 400 })).toBe(false);
    expect(runsOver({ scrollWidth: 402, clientWidth: 400 })).toBe(true);
  });
  it('is never less than it was for a figure that ticks', () => {
    expect(stepsNeeded(bar(401), 3)).toBe(3);
    expect(stepsNeeded(bar(600), 3)).toBe(4);
  });
  it('goes by another bar’s own list where it has one', () => {
    const asked: string[] = [];
    expect(stepsNeeded((steps) => { asked.push(steps); return true; }, 0, ['performance', 'full-screen'])).toBe(2);
    expect(asked).toEqual(['', 'performance']);
  });
});
