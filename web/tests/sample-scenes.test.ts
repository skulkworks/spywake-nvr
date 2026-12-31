import { describe, expect, it } from 'vitest';
import { driveScenes } from '../src/assets/samples/drive';

const walking = driveScenes['drive-person'];
const wind = driveScenes['drive-wind'];

describe('sample scenes', () => {
  it('keeps every box inside the picture', () => {
    for (const { x, y, width, height } of [...Object.values(walking.boxes), ...Object.values(wind.boxes)]) {
      expect(x).toBeGreaterThanOrEqual(0);
      expect(y).toBeGreaterThanOrEqual(0);
      expect(width).toBeGreaterThan(0);
      expect(height).toBeGreaterThan(0);
      expect(x + width).toBeLessThanOrEqual(1);
      expect(y + height).toBeLessThanOrEqual(1);
    }
  });

  it('keeps the parked car fixed and the walking person taller than wide in picture pixels', () => {
    expect(walking.boxes.car).toEqual(wind.boxes.car);
    const { width, height } = walking.boxes.person;
    expect(height).toBeGreaterThan(width * walking.aspect);
  });
});
