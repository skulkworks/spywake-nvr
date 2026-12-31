import { describe, expect, it } from 'vitest';
import { cameraReadoutLines, sameLines } from '../src/ui/camera-readout';
import { viewFigures, type Reading } from '../src/ui/readout';

const reading = (over: Partial<Reading> = {}): Reading => ({
  sampledAtMs: 1_000, scoredDrawn: 20, unclocked: 0, late: 0, dropped: 0, receivedBytes: 1_000, codec: 'hevc', width: 3840, height: 2160,
  profile: 'main', reason: 'size' as Reading['reason'], ...over,
});
const words = (lines: ReturnType<typeof cameraReadoutLines>) => lines.map((line) => line.map((part) => part.text).join(' · '));
const warned = (lines: ReturnType<typeof cameraReadoutLines>) => lines.flat().filter((part) => part.warn).map((part) => part.text);
const NO_HOLD = { us: 0, targetUs: 0, neededUs: 0, capUs: 400_000 };

describe('the camera screen’s performance figures', () => {
  it('say the stream, the rates, what was late or dropped, and the hold while boxes need one', () => {
    const figures = viewFigures(reading(), { fps: 19.9, mbps: 5.93, late: 0, dropped: 0 });
    expect(words(cameraReadoutLines(figures, NO_HOLD))).toEqual(['3840 × 2160 · Main · H.265', '20 fps · 5.9 Mbit/s', '0% late · 0 dropped']);
    expect(words(cameraReadoutLines(figures, { us: 210_000, targetUs: 205_400, neededUs: 205_400, capUs: 400_000 }))[3]).toBe('Held 210 ms for boxes · needs 205 · limit 400');
  });

  it('say nothing of a hold where none is made, though boxes would need one: boxes off, or "Picture soonest"', () => {
    const figures = viewFigures(reading(), { fps: 20, mbps: 6, late: 0, dropped: 0 });
    expect(cameraReadoutLines(figures, { us: 0, targetUs: 0, neededUs: 600_000, capUs: 400_000 })).toHaveLength(3);
    // On its way up from nothing it is said at once.
    expect(cameraReadoutLines(figures, { us: 0, targetUs: 205_000, neededUs: 205_000, capUs: 400_000 })).toHaveLength(4);
  });

  it('say – for what is not known yet, never 0', () => {
    const figures = viewFigures(reading({ profile: 'sub', width: 640, height: 360, codec: 'avc' }), { fps: null, mbps: null, late: null, dropped: null });
    expect(words(cameraReadoutLines(figures, NO_HOLD))).toEqual(['640 × 360 · Sub · H.264', '– fps · – Mbit/s', '– late · – dropped']);
  });

  it('mark in amber what is wrong: a fallback stream, late or dropped pictures, a hold that cannot be long enough', () => {
    const figures = viewFigures(reading({ profile: 'sub', reason: 'decoder-pressure' }), { fps: 12, mbps: 1, late: 0.2, dropped: 7 });
    expect(warned(cameraReadoutLines(figures, { us: 400_000, targetUs: 400_000, neededUs: 600_000, capUs: 400_000 }))).toEqual(['Sub', '20% late', '7 dropped', 'needs 600']);
    expect(warned(cameraReadoutLines(viewFigures(reading(), { fps: 20, mbps: 6, late: 0.01, dropped: 1 }), { us: 200_000, targetUs: 200_000, neededUs: 200_000, capUs: 400_000 }))).toEqual([]);
  });

  it('are drawn again only when a word changes', () => {
    const lines = cameraReadoutLines(viewFigures(reading(), { fps: 20, mbps: 6, late: 0, dropped: 0 }), NO_HOLD);
    expect(sameLines(lines, cameraReadoutLines(viewFigures(reading(), { fps: 20.1, mbps: 6, late: 0, dropped: 0 }), NO_HOLD))).toBe(true);
    expect(sameLines(lines, cameraReadoutLines(viewFigures(reading(), { fps: 21, mbps: 6, late: 0, dropped: 0 }), NO_HOLD))).toBe(false);
  });
});
