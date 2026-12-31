import { describe, expect, it } from 'vitest';
import type { Range } from '../src/lib/sw/api';
import {
  EVENT_MARGIN_US, clipFits, eventItemText, eventSaveState, eventSaveTarget, exportPath, rangeSaveState, rowEvent, saveEvent,
  type ExportAbility, type ExportAnswer, type RowSpan, type SavedEvent, type SaveDeps, type SaveInput, type SavePick, type SaveRequest,
} from '../src/ui/camera-save';
import type { EventTarget } from '../src/ui/camera-event-route';
import { knownOldest } from '../src/ui/camera-transport';
import { buildEventRows } from '../src/ui/events/list-model';
import { latestIncident } from '../src/ui/events/live';
import { incident, nextId } from './events-fakes';
import type { TimelineEvent } from '../src/ui/timeline/events';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';

// Save event: which event is saved, its range (the event with 3 s either side), the request, and
// what the toast says, a format change splitting the event into parts included.

const tz = 'Europe/London';
const at = (day: number, hour: number, minute = 0, second = 0) => localDateTimeToUtcUs({ year: 2026, month: 12, day }, hour, minute, second, tz);
const NOW = at(15, 14);
const limits = { export_max_duration_us: HOUR_US, export_max_bytes: 4_294_967_296, export_max_gaps: 128, playback_max_duration_us: 7 * 24 * HOUR_US };
const skipping: ExportAbility = { skipGaps: true, limits };
const plain: ExportAbility = { skipGaps: false, limits };
const eventRange = (event: SavedEvent, nowUs: number, oldest: { mainUs: number | null }): Range | null => {
  const state = eventSaveState(event, nowUs, oldest, skipping);
  return state.kind === 'ready' ? state.range : null;
};
const eventToSave = (input: SaveInput) => eventSaveTarget(input)?.event ?? null;

describe('the event’s range', () => {
  it('is the event with 3 s either side', () => {
    expect(EVENT_MARGIN_US).toBe(3 * SEC_US);
    expect(eventRange({ startUs: at(15, 11, 44, 5), endUs: at(15, 11, 44, 47) }, NOW, { mainUs: null }))
      .toEqual({ start_us: at(15, 11, 44, 2), end_us: at(15, 11, 44, 50) });
  });

  it('ends at now for an event still going on, and for one that ended less than 3 s ago', () => {
    expect(eventRange({ startUs: NOW - 20 * SEC_US, endUs: null }, NOW, { mainUs: null })).toEqual({ start_us: NOW - 23 * SEC_US, end_us: NOW });
    expect(eventRange({ startUs: NOW - 20 * SEC_US, endUs: NOW - SEC_US }, NOW, { mainUs: null })).toEqual({ start_us: NOW - 23 * SEC_US, end_us: NOW });
  });

  it('starts at the main stream’s oldest footage rather than before it', () => {
    const oldest = at(15, 9, 30);
    expect(eventRange({ startUs: oldest + SEC_US, endUs: oldest + 40 * SEC_US }, NOW, { mainUs: oldest }))
      .toEqual({ start_us: oldest, end_us: oldest + 43 * SEC_US });
  });

  it('is nothing when the footage is gone: the padded event wholly before the oldest main footage, or nothing between it and now', () => {
    // The reviewer's numbers: ended at 2 s, the oldest main footage from 10 s; padded it ends at 5 s.
    const t0 = at(15, 11);
    const gone = { startUs: t0, endUs: t0 + 2 * SEC_US };
    expect(eventRange(gone, NOW, { mainUs: t0 + 10 * SEC_US })).toBeNull();
    // Ending exactly where the footage starts leaves nothing either.
    expect(eventRange(gone, NOW, { mainUs: t0 + 5 * SEC_US })).toBeNull();
    // The oldest footage at now (all of it pruned up to now): nothing, not a range past now.
    expect(eventRange({ startUs: NOW - 20 * SEC_US, endUs: null }, NOW, { mainUs: NOW })).toBeNull();
    // Partly kept: the kept part.
    expect(eventRange(gone, NOW, { mainUs: t0 + 4 * SEC_US })).toEqual({ start_us: t0 + 4 * SEC_US, end_us: t0 + 5 * SEC_US });
  });

  it('says why it cannot be saved, and asks nothing, when its footage is gone or it is too long', () => {
    const t0 = at(15, 11);
    expect(eventSaveState({ startUs: t0, endUs: t0 + 2 * SEC_US }, NOW, { mainUs: t0 + 10 * SEC_US }, skipping))
      .toEqual({ kind: 'unavailable', reason: 'This event’s footage is no longer kept' });
    const tight: ExportAbility = { skipGaps: false, limits: { ...limits, export_max_duration_us: MIN_US } };
    expect(eventSaveState({ startUs: t0, endUs: t0 + 58 * SEC_US }, NOW, { mainUs: null }, tight))
      .toEqual({ kind: 'unavailable', reason: 'Longer than this server saves in one clip' });
    expect(eventSaveState({ startUs: t0, endUs: t0 + 40 * SEC_US }, NOW, { mainUs: null }, skipping))
      .toEqual({ kind: 'ready', range: { start_us: t0 - 3 * SEC_US, end_us: t0 + 43 * SEC_US } });
  });

  it('one check for every save of an event, a later part too: within the main stream’s footage and now, and none when main footage is known to be absent', () => {
    const t0 = at(15, 11);
    const gone = { kind: 'unavailable', reason: 'This event’s footage is no longer kept' };
    // Part 2 covers 20–30 s; the oldest main footage moves to 40 s: nothing of it is left, and nothing is asked.
    const part = { start_us: t0 + 20 * SEC_US, end_us: t0 + 30 * SEC_US };
    expect(rangeSaveState(part, NOW, { mainUs: t0 + 40 * SEC_US, mainAbsent: false }, skipping)).toEqual(gone);
    // To 25 s: what is left of it.
    expect(rangeSaveState(part, NOW, { mainUs: t0 + 25 * SEC_US, mainAbsent: false }, skipping))
      .toEqual({ kind: 'ready', range: { start_us: t0 + 25 * SEC_US, end_us: t0 + 30 * SEC_US } });
    expect(rangeSaveState(part, NOW, { mainUs: null, mainAbsent: false }, skipping)).toEqual({ kind: 'ready', range: part });
    // Up to now at the latest.
    expect(rangeSaveState(part, t0 + 26 * SEC_US, { mainUs: null, mainAbsent: false }, skipping))
      .toEqual({ kind: 'ready', range: { start_us: t0 + 20 * SEC_US, end_us: t0 + 26 * SEC_US } });
    // The mirror says this camera has sub footage and no main footage: an event and a part are both off.
    const subOnly = knownOldest({ earliestUs: null, mainEarliestUs: null }, { main: null, sub: { earliest_us: t0 } });
    expect(subOnly).toEqual({ anyUs: t0, mainUs: null, mainAbsent: true });
    expect(eventSaveState({ startUs: t0 + 20 * SEC_US, endUs: t0 + 30 * SEC_US }, NOW, subOnly, skipping)).toEqual(gone);
    expect(rangeSaveState(part, NOW, subOnly, skipping)).toEqual(gone);
    // Sub footage alone is not main footage; with no mirror entry, or a main stream in it, main is not known absent.
    expect(knownOldest({ earliestUs: null, mainEarliestUs: null }, null).mainAbsent).toBe(false);
    expect(knownOldest({ earliestUs: null, mainEarliestUs: null }, { main: { earliest_us: t0 }, sub: null }))
      .toEqual({ anyUs: t0, mainUs: t0, mainAbsent: false });
    // Too long for one clip: the same words as the event's.
    const tight: ExportAbility = { skipGaps: false, limits: { ...limits, export_max_duration_us: 5 * SEC_US } };
    expect(rangeSaveState(part, NOW, { mainUs: null, mainAbsent: false }, tight)).toEqual({ kind: 'unavailable', reason: 'Longer than this server saves in one clip' });
  });

  it('fits the server’s limits as a clip of the same length does', () => {
    const tight: ExportAbility = { skipGaps: false, limits: { ...limits, export_max_duration_us: MIN_US } };
    const range = eventRange({ startUs: at(15, 11, 0), endUs: at(15, 11, 0, 58) }, NOW, { mainUs: null })!;
    expect(clipFits(range.end_us - range.start_us, tight)).toBe(false);
    expect(clipFits(range.end_us - range.start_us, { ...tight, limits: { ...limits, export_max_duration_us: 64 * SEC_US } })).toBe(true);
  });
});

describe('the Save menu’s item', () => {
  it('names the event’s own times, the day when not today, and "now" while it goes on', () => {
    expect(eventItemText({ startUs: at(15, 11, 44, 5), endUs: at(15, 11, 44, 47) }, NOW, tz)).toBe('Event 11:44:05–11:44:47');
    expect(eventItemText({ startUs: at(14, 23, 59, 40), endUs: at(15, 0, 0, 10) }, NOW, tz)).toBe('Event Yesterday 23:59:40–00:00:10');
    expect(eventItemText({ startUs: at(15, 13, 59, 30), endUs: null }, NOW, tz)).toBe('Event 13:59:30–now');
    expect(eventItemText({ startUs: at(14, 23, 59, 30), endUs: null }, at(15, 0, 0, 20), tz)).toBe('Event Yesterday 23:59:30–now');
  });
});

describe('which event is saved', () => {
  const mark = (id: string, startS: number, endS: number, extra: Partial<TimelineEvent> = {}): TimelineEvent => ({
    id, startUs: at(15, 11, 0, startS), endUs: at(15, 11, 0, endS), classes: ['person'], ...extra,
  });
  // Two clips of one grouped row (0–20 s and 40–55 s), and an event of its own at 150–170 s.
  const first = mark('a', 0, 20);
  const second = mark('b', 40, 55);
  const apart = mark('c', 150, 170);
  const motion = mark('m', 100, 140, { classes: ['motion'] });
  const events = [first, second, motion, apart];
  const member = (event: TimelineEvent) => ({ id: event.id, start_us: event.startUs, end_us: event.endUs });
  const group = { members: [member(first), member(second)], startUs: first.startUs, endUs: second.endUs, active: false };
  const rows = [{ members: [member(apart)], startUs: apart.startUs, endUs: apart.endUs, active: false }, group];
  const base = { selectedId: null, rows, events, playheadUs: null };
  // How the selected incident was picked: a clip on its own (a mark on the track, a link's `ev`), or a row of a list.
  const clip = (target: EventTarget): SavePick => ({ kind: 'clip', id: target.id, target });
  const rowPick = (id: string, row: RowSpan | null): SavePick => ({ kind: 'row', id, row });

  it('a clip picked on its own saves only that clip, inside a grouped row too; a row picked saves the whole row', () => {
    // The second clip's mark picked on the camera screen's track: 40–55 s, not the row's 0–55 s.
    expect(eventToSave({ ...base, selectedId: 'b', pick: clip(second) })).toEqual({ startUs: second.startUs, endUs: second.endUs });
    expect(eventToSave({ ...base, selectedId: 'a', pick: clip(first) })).toEqual({ startUs: first.startUs, endUs: first.endUs });
    // In the events browser's player, a mark picked on its track while the header shows the row: the clip.
    expect(eventToSave({ ...base, selectedId: 'b', embeddedRow: group, pick: clip(second) })).toEqual({ startUs: second.startUs, endUs: second.endUs });
    // The row picked, in the camera's list or the browser's: the whole row, whichever of its clips it opened at.
    expect(eventToSave({ ...base, selectedId: 'a', pick: rowPick('a', group) })).toEqual({ startUs: first.startUs, endUs: second.endUs });
    expect(eventToSave({ ...base, selectedId: 'b', embeddedRow: group, pick: rowPick('b', group) })).toEqual({ startUs: first.startUs, endUs: second.endUs });
    // A clip opened from a link at a later clip of a row (its target carries the row's start): still only the clip.
    const linked = { id: 'b', startUs: second.startUs, endUs: second.endUs, active: false, rowStartUs: first.startUs };
    expect(eventToSave({ ...base, selectedId: 'b', events: [], pick: clip(linked) })).toEqual({ startUs: second.startUs, endUs: second.endUs });
    // A pick of an incident no longer selected says nothing about the one that is.
    expect(eventToSave({ ...base, selectedId: 'a', pick: clip(second) })).toEqual({ startUs: first.startUs, endUs: second.endUs });
  });

  it('a group stays the group: a selected row hidden by a filter, and the browser’s row under the playhead', () => {
    // A grouped row of three clips, 20–35 s, 30–45 s and 50–70 s; the second is the one opened or playing.
    const t = (s: number) => at(15, 11, 0, s);
    const clips = [mark('p', 20, 35), mark('q', 30, 45), mark('r', 50, 70)];
    const three = { members: clips.map(member), startUs: t(20), endUs: t(70), active: false };
    const padded = (event: SavedEvent | null) => eventRange(event!, NOW, { mainUs: null });
    const whole = { start_us: t(17), end_us: t(73) };
    // Picked as a row on the camera screen, then a class filter hides the row from the camera's list: still the group.
    expect(padded(eventToSave({ ...base, selectedId: 'q', pick: rowPick('q', three), rows: [], events: clips }))).toEqual(whole);
    // Picked while its last clip went on: the clips' ends as the track has them now.
    const going = { ...three, members: [member(clips[0]), member(clips[1]), { ...member(clips[2]), end_us: null }], endUs: null, active: true };
    expect(padded(eventToSave({ ...base, selectedId: 'q', pick: rowPick('q', going), rows: [], events: clips }))).toEqual(whole);
    // In the events browser's player, back from live to inside the second clip without picking a mark: the browser's row.
    expect(padded(eventToSave({ ...base, embeddedRow: three, rows: [], events: clips, playheadUs: t(40) }))).toEqual(whole);
    // A single clip picked on its own saves only itself: 27–48 s.
    expect(padded(eventToSave({ ...base, selectedId: 'q', pick: clip(clips[1]), embeddedRow: three, rows: [], events: clips })))
      .toEqual({ start_us: t(27), end_us: t(48) });
  });

  it('a row selected in a list saves the whole row: the grouped row from its first clip’s start to its last clip’s end', () => {
    expect(eventToSave({ ...base, selectedId: 'a' })).toEqual({ startUs: first.startUs, endUs: second.endUs });
    expect(eventToSave({ ...base, selectedId: 'b' })).toEqual({ startUs: first.startUs, endUs: second.endUs });
    expect(eventToSave({ ...base, selectedId: 'c' })).toEqual({ startUs: apart.startUs, endUs: apart.endUs });
  });

  it('in the events browser’s player, saves the browser’s row, the one its header shows', () => {
    // The browser's list may group differently from the camera's own (its filters), and knows the row first.
    const early = { id: 'z', start_us: at(15, 10, 59, 50), end_us: at(15, 10, 59, 55) };
    const late = { id: 'y', start_us: at(15, 11, 1, 20), end_us: at(15, 11, 1, 30) };
    const embeddedRow = { members: [early, member(second), late], startUs: early.start_us, endUs: late.end_us, active: false };
    expect(eventToSave({ ...base, selectedId: 'b', embeddedRow })).toEqual({ startUs: at(15, 10, 59, 50), endUs: at(15, 11, 1, 30) });
    // A selected clip the browser's row does not hold (a mark picked in the player, not yet taken by the browser).
    expect(eventToSave({ ...base, selectedId: 'c', embeddedRow })).toEqual({ startUs: apart.startUs, endUs: apart.endUs });
  });

  it('a grouped row has one span from all its members, whichever is selected and from either entry point', () => {
    // The pre-roll went up between the two clips: in activity order the first clip starts at 30 s and the second,
    // whose activity is later, at 20 s. The row shows and opens at its first member's start (30 s).
    const a = { id: 'a', start_us: at(15, 11, 0, 30), end_us: at(15, 11, 0, 45) };
    const b = { id: 'b', start_us: at(15, 11, 0, 20), end_us: at(15, 11, 1, 10) };
    const row = { members: [a, b], startUs: a.start_us, endUs: b.end_us, active: false };
    const span = { startUs: at(15, 11, 0, 20), endUs: at(15, 11, 1, 10) };
    expect(rowEvent(row)).toEqual(span);
    for (const selectedId of ['a', 'b']) {
      expect(eventToSave({ ...base, rows: [row], selectedId })).toEqual(span);
      expect(eventToSave({ ...base, rows: [], embeddedRow: row, selectedId })).toEqual(span);
    }
    // Under the playhead too, in the first clip.
    expect(eventToSave({ ...base, rows: [row], events: [mark('a', 30, 45)], playheadUs: at(15, 11, 0, 40) })).toEqual(span);
    // A member still going on keeps the row open-ended, as does the row's own flag.
    expect(rowEvent({ ...row, members: [a, { ...b, end_us: null }], endUs: null, active: true })).toEqual({ startUs: span.startUs, endUs: null });
  });

  it('without a row, saves the incident as the track has it, else the screen’s own pick', () => {
    const picked = { id: 'x', startUs: at(15, 12), endUs: at(15, 12, 0, 30), active: false };
    expect(eventToSave({ ...base, selectedId: 'x', pick: clip(picked) })).toEqual({ startUs: at(15, 12), endUs: at(15, 12, 0, 30) });
    expect(eventToSave({ ...base, selectedId: 'x', rows: [], events: [mark('x', 5, 9)] })).toEqual({ startUs: at(15, 11, 0, 5), endUs: at(15, 11, 0, 9) });
    expect(eventToSave({ ...base, selectedId: 'x', rows: [], events: [] })).toBeNull();
  });

  it('a clip picked while it went on ends where the track now says it ended, the pick only a fallback', () => {
    // Picked as a mark while going on, outside the camera list's filter (no row): the track has since seen it end at
    // 14 s; it is now 60 s.
    const t0 = at(15, 11);
    const picked = { id: 'x', startUs: t0, endUs: null, active: true };
    const track = { id: 'x', startUs: t0, endUs: t0 + 14 * SEC_US, classes: ['person' as const] };
    const event = eventToSave({ ...base, rows: [], selectedId: 'x', pick: clip(picked), events: [track] });
    expect(event).toEqual({ startUs: t0, endUs: t0 + 14 * SEC_US });
    expect(eventRange(event!, t0 + 60 * SEC_US, { mainUs: null })).toEqual({ start_us: t0 - 3 * SEC_US, end_us: t0 + 17 * SEC_US });
    // Still going on by the track: up to now.
    expect(eventToSave({ ...base, rows: [], selectedId: 'x', pick: clip(picked), events: [{ ...track, active: true }] })).toEqual({ startUs: t0, endUs: null });
    // Not on the track (scrolled out of the loaded range): the pick as it was.
    expect(eventToSave({ ...base, rows: [], selectedId: 'x', pick: clip(picked), events: [] })).toEqual({ startUs: t0, endUs: null });
  });

  it('saves an event still going on up to now (no end)', () => {
    const open = { members: [{ ...member(first), end_us: null }], startUs: first.startUs, endUs: null, active: true };
    expect(eventToSave({ ...base, selectedId: 'a', rows: [open] })).toEqual({ startUs: first.startUs, endUs: null });
    expect(eventToSave({ ...base, selectedId: 'z', rows: [], events: [mark('z', 0, 1, { active: true })] })).toEqual({ startUs: first.startUs, endUs: null });
  });

  it('with nothing selected, saves the event playing under the playhead, and its row; nothing while live or between events', () => {
    expect(eventToSave({ ...base, playheadUs: at(15, 11, 0, 45) })).toEqual({ startUs: first.startUs, endUs: second.endUs });
    expect(eventToSave({ ...base, playheadUs: at(15, 11, 2, 40) })).toEqual({ startUs: apart.startUs, endUs: apart.endUs });
    // Between the clips of a row, outside every event, on plain motion (not an event's mark), and live.
    expect(eventToSave({ ...base, playheadUs: at(15, 11, 0, 30) })).toBeNull();
    expect(eventToSave({ ...base, playheadUs: at(15, 11, 1, 50) })).toBeNull();
    expect(eventToSave({ ...base, playheadUs: null })).toBeNull();
  });

  it('under the playhead, the newest event that has started wins, and an event going on reaches it', () => {
    const late = mark('d', 10, 30);
    expect(eventToSave({ ...base, rows: [], events: [first, late], playheadUs: at(15, 11, 0, 15) })).toEqual({ startUs: late.startUs, endUs: late.endUs });
    const going = mark('e', 0, 1, { active: true });
    expect(eventToSave({ ...base, rows: [], events: [going], playheadUs: at(15, 11, 5) })).toEqual({ startUs: going.startUs, endUs: null });
  });

  it('the selected event wins over the one under the playhead', () => {
    expect(eventToSave({ ...base, selectedId: 'c', playheadUs: at(15, 11, 0, 10) })).toEqual({ startUs: apart.startUs, endUs: apart.endUs });
  });
});

/** A server for the save flow: answers by the request's range, records what was asked and downloaded. */
function server(answer: (range: Range) => ExportAnswer) {
  const asked: Range[] = [];
  const downloads: { path: string; fileName: string }[] = [];
  const deps: SaveDeps = {
    check: async (query) => {
      asked.push({ start_us: query.start_us, end_us: query.end_us });
      return answer({ start_us: query.start_us, end_us: query.end_us });
    },
    download: (path, fileName) => downloads.push({ path, fileName }),
  };
  return { deps, asked, downloads };
}
const ok = (range: Range, gaps = ''): ExportAnswer => {
  const headers: Record<string, string> = { 'X-Gaps': gaps, 'X-Start-Us': String(range.start_us), 'X-End-Us': String(range.end_us) };
  return { kind: 'ok', header: (name) => headers[name] ?? null };
};
const refused = (status: number, code: string | null = null, changeUs: number | null = null): ExportAnswer => ({ kind: 'refused', status, code, changeUs });

describe('the events browser’s selected incident', () => {
  it('follows its incident to its end when the list does not hold it, so the header saves up to that end', () => {
    // A mark outside the browser's filter picked in the player while it went on, looked up before it closed: it ended
    // at 14 s, and it is now 60 s. The header's row is built from the browser's copy of the incident.
    const t0 = at(15, 11);
    const id = nextId();
    const looked = incident({ id, start_us: t0, end_us: null });
    const final = { ...looked, end_us: t0 + 14 * SEC_US };
    const live = { open: new Map(), recentlyEnded: (wanted: string) => (wanted === id ? final : undefined) };
    const current = latestIncident(looked, live);
    expect(current).toBe(final);
    const row = buildEventRows([current], { timeZone: tz })[0];
    expect(eventRange(rowEvent(row), t0 + 60 * SEC_US, { mainUs: null })).toEqual({ start_us: t0 - 3 * SEC_US, end_us: t0 + 17 * SEC_US });
    // Still open: the live row (a newer version, a class added); unknown to the live incidents: as it was.
    const newer = { ...looked, classes: [1, 2] };
    expect(latestIncident(looked, { open: new Map([[id, newer]]), recentlyEnded: () => undefined })).toBe(newer);
    expect(latestIncident(looked, { open: new Map(), recentlyEnded: () => undefined })).toBe(looked);
    // An incident that has ended does not change again.
    expect(latestIncident(final, { open: new Map([[id, newer]]), recentlyEnded: () => undefined })).toBe(final);
  });
});

describe('save event', () => {
  const range = eventRange({ startUs: at(15, 11, 44, 5), endUs: at(15, 11, 44, 47) }, NOW, { mainUs: null })!;
  const request: SaveRequest = { cameraId: 'cam-1', cameraName: 'Front porch', range, ability: skipping, nowUs: NOW, timeZone: tz };

  it('asks for the main stream over the event ± 3 s with gaps=skip, and downloads that export', async () => {
    const s = server((r) => ok(r));
    const outcome = await saveEvent(s.deps, request);
    expect(s.asked).toEqual([range]);
    const path = `/v0/cameras/cam-1/export?stream=main&start_us=${at(15, 11, 44, 2)}&end_us=${at(15, 11, 44, 50)}&gaps=skip`;
    expect(s.downloads).toEqual([{ path, fileName: 'Front porch 2026-12-15 11-44-02.mp4' }]);
    expect(outcome).toEqual({ kind: 'saving', text: 'Saving Front porch 11:44:02–11:44:50 · MP4', fileName: 'Front porch 2026-12-15 11-44-02.mp4', gaps: [], next: null });
  });

  it('without the server’s export.skip_gaps, asks without gaps=skip', async () => {
    const s = server((r) => ok(r));
    await saveEvent(s.deps, { ...request, ability: plain });
    expect(s.downloads[0].path).toBe(exportPath('cam-1', { stream: 'main', ...range }));
    expect(s.downloads[0].path).not.toContain('gaps=');
  });

  it('says what X-Gaps left out (a grouped row’s time between its clips)', async () => {
    const gap = `${at(15, 11, 44, 20)}-${at(15, 11, 44, 32)}`;
    const s = server((r) => ok(r, gap));
    expect((await saveEvent(s.deps, request)).text).toBe('Saving Front porch 11:44:02–11:44:50 · MP4 · 12 seconds with no recording left out');
  });

  it('says why not as Save clip does, and offers nothing', async () => {
    const s = server(() => refused(410, 'expired'));
    expect(await saveEvent(s.deps, request)).toEqual({
      kind: 'failed', text: 'Part of this clip is no longer on the server: older footage was removed to make room.', offer: null, next: null,
    });
    const busy = server(() => refused(429, 'rate_limited'));
    expect(await saveEvent(busy.deps, { ...request, askedMomentsAgo: true })).toMatchObject({
      kind: 'failed', text: 'The last clip was asked for moments ago. Try again in a few seconds, or when its download has finished.', next: null,
    });
    expect(busy.downloads).toEqual([]);
  });

  it('on 409 format_change saves the part before the change at once, and offers the rest as part 2', async () => {
    const change = at(15, 11, 44, 30);
    const s = server((r) => (r.end_us > change ? refused(409, 'format_change', change) : ok(r)));
    const outcome = await saveEvent(s.deps, request);
    // The whole, refused; the part before the change, asked and saved. Nothing after it is asked.
    expect(s.asked).toEqual([range, { start_us: range.start_us, end_us: change }]);
    expect(s.downloads.map((d) => d.path)).toEqual([exportPath('cam-1', { stream: 'main', start_us: range.start_us, end_us: change, gaps: 'skip' })]);
    expect(outcome).toEqual({
      kind: 'saving', fileName: 'Front porch 2026-12-15 11-44-02.mp4', gaps: [],
      text: 'Saving Front porch 11:44:02–11:44:30 · MP4 · part 1 of the event: the camera’s video format changes at 11:44:30',
      next: { range: { start_us: change, end_us: range.end_us }, part: 2 },
    });
  });

  it('saves the rest as part 2, and a third part when the rest crosses another change', async () => {
    const change = at(15, 11, 44, 30);
    const s = server((r) => ok(r));
    expect(await saveEvent(s.deps, { ...request, range: { start_us: change, end_us: range.end_us } }, 2)).toMatchObject({
      kind: 'saving', text: 'Saving Front porch 11:44:30–11:44:50 · MP4 · part 2 of the event', next: null,
    });
    const again = at(15, 11, 44, 40);
    const t = server((r) => (r.end_us > again ? refused(409, 'format_change', again) : ok(r)));
    expect(await saveEvent(t.deps, { ...request, range: { start_us: change, end_us: range.end_us } }, 2)).toMatchObject({
      kind: 'saving', text: 'Saving Front porch 11:44:30–11:44:40 · MP4 · part 2 of the event: the camera’s video format changes at 11:44:40',
      next: { range: { start_us: again, end_us: range.end_us }, part: 3 },
    });
  });

  it('a later part refused while the part before still holds the slot (429), or by a busy or unreachable server, keeps its offer', async () => {
    const rest = { start_us: at(15, 11, 44, 30), end_us: range.end_us };
    for (const answer of [refused(429, 'rate_limited'), refused(503, 'unavailable'), { kind: 'unreachable' } as ExportAnswer]) {
      const s = server(() => answer);
      const outcome = await saveEvent(s.deps, { ...request, range: rest, askedMomentsAgo: true }, 2);
      expect(outcome).toMatchObject({ kind: 'failed', next: { range: rest, part: 2 } });
      expect(s.downloads).toEqual([]);
    }
    expect((await saveEvent(server(() => refused(429, 'rate_limited')).deps, { ...request, range: rest, askedMomentsAgo: true }, 2)).text)
      .toBe('The last clip was asked for moments ago. Try again in a few seconds, or when its download has finished.');
    // Any other refusal of it does not.
    expect(await saveEvent(server(() => refused(410, 'expired')).deps, { ...request, range: rest }, 2)).toMatchObject({ kind: 'failed', next: null });
  });

  it('a later part keeps its offer when its second HEAD, for the part before another change, fails for a while', async () => {
    const rest = { start_us: at(15, 11, 44, 30), end_us: range.end_us };
    const again = at(15, 11, 44, 40);
    for (const passing of [refused(429, 'rate_limited'), refused(503, 'unavailable'), { kind: 'unreachable' } as ExportAnswer]) {
      const s = server((r) => (r.end_us > again ? refused(409, 'format_change', again) : passing));
      const outcome = await saveEvent(s.deps, { ...request, range: rest, askedMomentsAgo: true }, 2);
      expect(s.asked).toEqual([rest, { start_us: rest.start_us, end_us: again }]);
      expect(outcome).toMatchObject({ kind: 'failed', offer: null, next: { range: rest, part: 2 } });
      expect(s.downloads).toEqual([]);
    }
    // The first part's second HEAD failing so offers nothing: there is no part to come back to.
    const first = server((r) => (r.end_us > again ? refused(409, 'format_change', again) : refused(429, 'rate_limited')));
    expect(await saveEvent(first.deps, request)).toMatchObject({ kind: 'failed', next: null });
  });

  it('a format change with no usable change point, or a part before it that is refused, saves nothing and offers nothing', async () => {
    const none = server(() => refused(409, 'format_change', null));
    expect(await saveEvent(none.deps, request)).toEqual({
      kind: 'failed', text: 'This clip crosses a change in the camera’s video format, so it cannot be saved as one file.', offer: null, next: null,
    });
    expect(none.asked).toHaveLength(1);
    const change = at(15, 11, 44, 30);
    const s = server((r) => (r.end_us > change ? refused(409, 'format_change', change) : refused(410, 'expired')));
    expect(await saveEvent(s.deps, request)).toEqual({
      kind: 'failed', text: 'Part of this clip is no longer on the server: older footage was removed to make room.', offer: null, next: null,
    });
    expect(s.downloads).toEqual([]);
  });
});
