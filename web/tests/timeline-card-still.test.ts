// The preview card over a gap with stored stills: what each slot says with a still, without one, and while one
// is on its way; and what the picture snippet is told.
import { describe, expect, it } from 'vitest';
import { buildPreviewCard, type CardStill, type PreviewCardInput } from '../src/ui/timeline/card';
import { cardPicture } from '../src/ui/timeline/card-place';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';

describe('the preview card over a gap with stills', () => {
  const tz = 'America/Boise';
  const day = { year: 2026, month: 12, day: 13 };
  const nowUs = localDateTimeToUtcUs(day, 12, 0, 0, tz);
  const at = (h: number, m: number, s: number) => localDateTimeToUtcUs(day, h, m, s, tz);
  const gap = { kind: 'gap' as const, startUs: at(11, 40, 0), endUs: at(11, 52, 0), openStart: false, openEnd: false };
  const timeUs = at(11, 43, 15);
  const base: PreviewCardInput = { timeUs, nowUs, timeZone: tz, view: { spanUs: HOUR_US, widthPx: 1000 }, coverage: gap };
  const card = (still: CardStill | null) => buildPreviewCard({ ...base, still });

  it('without stills (no analysis on the server), says No recording as before', () => {
    expect(card(null)).toEqual({
      state: 'gap', stateDot: 'none', label: 'No recording', timeText: '11:43:15', classIcons: [], detail: '11:40–11:52 · 12m',
      picture: { kind: 'message', text: 'No recording' },
    });
  });

  it('with a still near the time, shows it with its own time, says No video, and keeps the gap’s span', () => {
    const data = card({ forUs: timeUs, pictureUs: at(11, 43, 10) });
    expect(data).toEqual({
      state: 'gap', stateDot: 'none', label: 'No video', timeText: '11:43:15', classIcons: [], detail: '11:40–11:52 · 12m',
      picture: { kind: 'still', stillUs: at(11, 43, 10), text: 'Still · 11:43:10' },
    });
    expect(cardPicture(data.picture, true, 'normal')).toEqual({ frameTimeUs: null, up: true, size: 'normal', stillUs: at(11, 43, 10) });
  });

  it('with no still near the time (the server had none, or answered 404), says No recording', () => {
    expect(card({ forUs: timeUs, pictureUs: null }).picture).toEqual({ kind: 'message', text: 'No recording' });
    // A still answered for this time but outside the gap (in footage) is no still of the gap.
    expect(card({ forUs: timeUs, pictureUs: at(11, 39, 55) }).picture).toEqual({ kind: 'message', text: 'No recording' });
  });

  it('while the still for this time is on its way, shows the last still of this gap with its own time, else a blank slot', () => {
    // The finger moved on: the still answered for 11:43:00 stays, labelled with its own time, until the next lands.
    const meanwhile = card({ forUs: at(11, 43, 0), pictureUs: at(11, 43, 0) });
    expect(meanwhile.label).toBe('No video');
    expect(meanwhile.picture).toEqual({ kind: 'still', stillUs: at(11, 43, 0), text: 'Still · 11:43:00' });
    // Nothing of this gap yet (the last answer was none, or a still of another gap): blank, labelled Gap.
    for (const still of [{ forUs: at(11, 43, 0), pictureUs: null }, { forUs: at(10, 0, 0), pictureUs: at(10, 0, 0) }, { forUs: null, pictureUs: null }]) {
      const data = card(still);
      expect(data.label).toBe('No recording');
      expect(data.picture).toEqual({ kind: 'still', stillUs: null, text: '' });
      expect(cardPicture(data.picture, true, 'compact')).toEqual({ frameTimeUs: null, up: true, size: 'compact', stillUs: null });
    }
  });

  it('leaves every other state alone: footage, the live edge, the future', () => {
    const still = { forUs: timeUs, pictureUs: timeUs };
    expect(buildPreviewCard({ ...base, coverage: { kind: 'recorded' }, still }).picture).toEqual({ kind: 'frame', frameTimeUs: timeUs });
    expect(buildPreviewCard({ ...base, timeUs: nowUs - 10 * SEC_US, still }).state).toBe('live');
    expect(buildPreviewCard({ ...base, timeUs: nowUs + MIN_US, still }).state).toBe('future');
    // The snippet is told no still for a frame.
    expect(cardPicture({ kind: 'frame', frameTimeUs: timeUs }, true, 'normal')).toEqual({ frameTimeUs: timeUs, up: true, size: 'normal' });
  });

  it('starts the detail with the day for a gap on another day, still or not', () => {
    const yesterday = { year: 2026, month: 12, day: 12 };
    const t = localDateTimeToUtcUs(yesterday, 9, 0, 0, tz);
    const y = { kind: 'gap' as const, startUs: localDateTimeToUtcUs(yesterday, 8, 0, 0, tz), endUs: localDateTimeToUtcUs(yesterday, 10, 0, 0, tz), openStart: false, openEnd: false };
    const data = buildPreviewCard({ ...base, timeUs: t, coverage: y, still: { forUs: t, pictureUs: t - 4 * SEC_US } });
    expect(data.detail).toBe('Yesterday · 08:00–10:00 · 2h');
    expect(data.picture).toEqual({ kind: 'still', stillUs: t - 4 * SEC_US, text: 'Still · 08:59:56' });
  });
});
