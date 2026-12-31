import { describe, expect, it } from 'vitest';
import { restoredScrollTop } from '../src/ui/settings/camera-scroll';

describe('camera step scroll restoration', () => {
  it('keeps the anchor offset when the destination group stays in view', () => {
    // Target group sits at y=700 in scroll coordinates (height 300); reader was 80px into it on the previous camera.
    expect(restoredScrollTop({
      targetTop: 700,
      targetHeight: 300,
      anchorOffset: -80,
      viewportHeight: 800,
      scrollHeight: 2000,
    })).toBe(780);
  });

  it('keeps a positive offset when the anchor started below the viewport top', () => {
    expect(restoredScrollTop({
      targetTop: 650,
      targetHeight: 300,
      anchorOffset: 24,
      viewportHeight: 800,
      scrollHeight: 2000,
    })).toBe(626);
  });

  it('brings a shorter destination group into view instead of scrolling past its bottom', () => {
    // Reader was 450px into a tall source group, but destination group is only 220px tall.
    // Its top is placed at the viewport top so the whole group (including its bottom) is visible.
    expect(restoredScrollTop({
      targetTop: 500,
      targetHeight: 220,
      anchorOffset: -450,
      viewportHeight: 800,
      scrollHeight: 2000,
    })).toBe(500);
  });

  it('places the bottom of a destination group taller than the viewport at the viewport bottom when scrolled past it', () => {
    // Destination group is 1000px tall in a 600px viewport; reader was 1150px into the source group.
    expect(restoredScrollTop({
      targetTop: 500,
      targetHeight: 1000,
      anchorOffset: -1150,
      viewportHeight: 600,
      scrollHeight: 2400,
    })).toBe(900);
  });

  it('clamps to the maximum scroll position on a shorter destination page', () => {
    expect(restoredScrollTop({
      targetTop: 900,
      targetHeight: 300,
      anchorOffset: -40,
      viewportHeight: 800,
      scrollHeight: 1200,
    })).toBe(400);
  });

  it('clamps negative targets to 0', () => {
    expect(restoredScrollTop({
      targetTop: 40,
      targetHeight: 300,
      anchorOffset: 100,
      viewportHeight: 800,
      scrollHeight: 1600,
    })).toBe(0);
  });
});
