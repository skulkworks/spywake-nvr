import { describe, expect, it } from 'vitest';
import { buildPreviewCard, previewCardAt, type CardInteraction, type PreviewCardData } from '../src/ui/timeline/card';
import { prepareCoverageHistory } from '../src/ui/timeline/coverage';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { labCase } from '../src/ui/timeline/lab/cases';

// The card's content for a time in each lab case, worked out from the same prepared coverage history the track
// draws. A 1 h view 1000 px wide: the live snap distance is 72 s.
const view = { spanUs: HOUR_US, widthPx: 1000 };
const london = (day: number, hour: number, minute = 0, second = 0) =>
  localDateTimeToUtcUs({ year: 2026, month: 12, day }, hour, minute, second, 'Europe/London');

function historyOf(id: string) {
  const c = labCase(id);
  return { c, history: prepareCoverageHistory({ ...c.coverage, nowUs: c.nowUs, loadedDays: c.loadedDays, timeZone: c.timeZone }) };
}

type Expected = Pick<PreviewCardData, 'state' | 'label' | 'timeText' | 'detail'> & { picture?: PreviewCardData['picture']['kind'] };

const rows: Array<{ id: string; timeUs: number; interaction?: CardInteraction; want: Expected }> = [
  { id: 'normal', timeUs: london(13, 11), want: { state: 'recorded', label: 'Recorded', timeText: '11:00:00', detail: '', picture: 'frame' } },
  { id: 'normal', timeUs: london(13, 12), want: { state: 'gap', label: 'No recording', timeText: '12:00:00', detail: '11:50–12:05 · 15m' } },
  { id: 'normal', timeUs: london(13, 12, 10), want: { state: 'gap', label: 'No recording', timeText: '12:10:00', detail: '12:09–12:11 · 2m', picture: 'message' } },
  { id: 'normal', timeUs: london(13, 7), want: { state: 'gap', label: 'No recording', timeText: '07:00:00', detail: '06:00–08:14 · 2h 14m' } },
  { id: 'normal', timeUs: london(13, 14, 59), want: { state: 'live', label: 'Live', timeText: 'now', detail: 'Let go to go live', picture: 'frame' } },
  { id: 'normal', timeUs: london(13, 14, 59), interaction: 'hover', want: { state: 'live', label: 'Live', timeText: 'now', detail: 'Click to go live' } },
  { id: 'normal', timeUs: london(13, 15, 5), interaction: 'hover', want: { state: 'future', label: 'Later than now', timeText: '15:05:00', detail: '', picture: 'message' } },
  { id: 'normal', timeUs: london(12, 10, 0, 30), want: { state: 'recorded', label: 'Recorded', timeText: '10:00:30', detail: 'Yesterday' } },
  { id: 'normal', timeUs: london(11, 10), want: { state: 'loading', label: 'Loading Fri 11 Dec…', timeText: '10:00:00', detail: '', picture: 'loading' } },
  { id: 'normal', timeUs: london(1, 0) - MIN_US, want: { state: 'before-oldest', label: 'No recording', timeText: '23:59:00', detail: 'Mon 30 Nov' } },
  { id: 'sub-only', timeUs: london(13, 13, 30), want: { state: 'sub-only', label: 'Recorded', timeText: '13:30:00', detail: 'Low quality' } },
  { id: 'midnight', timeUs: london(13, 23), want: { state: 'loading', label: 'Loading yesterday…', timeText: '23:00:00', detail: '' } },
  { id: 'midnight', timeUs: london(14, 0, 20), want: { state: 'recorded', label: 'Recorded', timeText: '00:20:00', detail: '' } },
  { id: 'before-oldest', timeUs: london(13, 8, 50), want: { state: 'before-oldest', label: 'No recording', timeText: '08:50:00', detail: '' } },
  { id: 'before-oldest', timeUs: london(13, 9), want: { state: 'recorded', label: 'Recorded', timeText: '09:00:00', detail: '' } },
  { id: 'nothing', timeUs: london(13, 14), want: { state: 'no-footage', label: 'Nothing recorded', timeText: '14:00:00', detail: '' } },
  { id: 'open-gap', timeUs: london(13, 0, 10), want: { state: 'gap', label: 'No recording', timeText: '00:10:00', detail: '' } },
  { id: 'open-gap', timeUs: london(13, 1), want: { state: 'gap', label: 'No recording', timeText: '01:00:00', detail: '00:50–01:10 · 20m' } },
  { id: 'live', timeUs: london(13, 13, 50), interaction: 'hover', want: { state: 'gap', label: 'No recording', timeText: '13:50:00', detail: '13:40–14:02 · 22m' } },
];

describe('previewCardAt', () => {
  it.each(rows)('$id at $want.timeText ($want.state, $interaction)', ({ id, timeUs, interaction, want }) => {
    const { c, history } = historyOf(id);
    const card = previewCardAt({ history, timeUs, nowUs: c.nowUs, view, interaction });
    const { picture, ...text } = want;
    expect({ state: card.state, label: card.label, timeText: card.timeText, detail: card.detail }).toEqual(text);
    if (picture) expect(card.picture.kind).toBe(picture);
  });

  it('gives what buildPreviewCard gives for the point state, the oldest footage and the time zone', () => {
    const { c, history } = historyOf('normal');
    const timeUs = london(13, 12, 10);
    expect(previewCardAt({ history, timeUs, nowUs: c.nowUs, view })).toEqual(
      buildPreviewCard({
        timeUs,
        nowUs: c.nowUs,
        timeZone: 'Europe/London',
        view,
        coverage: { kind: 'gap', startUs: london(13, 12, 9), endUs: london(13, 12, 11), openStart: false, openEnd: false },
        earliestUs: london(1, 0),
      }),
    );
  });

  it('follows a running now: a time that was the future is the live edge a few seconds later', () => {
    const { c, history } = historyOf('live');
    const timeUs = c.nowUs + 5 * SEC_US;
    expect(previewCardAt({ history, timeUs, nowUs: c.nowUs, view, interaction: 'hover' }).state).toBe('future');
    expect(previewCardAt({ history, timeUs, nowUs: c.nowUs + 10 * SEC_US, view, interaction: 'hover' }).state).toBe('live');
  });
});

describe('hover text', () => {
  it('has no "let go" wording in any state', () => {
    for (const id of ['normal', 'live', 'midnight', 'before-oldest', 'nothing', 'sub-only']) {
      const { c, history } = historyOf(id);
      for (let t = c.nowUs - 30 * HOUR_US; t <= c.nowUs + HOUR_US; t += 7 * MIN_US) {
        const card = previewCardAt({ history, timeUs: t, nowUs: c.nowUs, view, interaction: 'hover' });
        expect(`${card.label} ${card.detail}`, `${id} ${t}`).not.toMatch(/let go/i);
      }
    }
  });
});
