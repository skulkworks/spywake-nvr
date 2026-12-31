import { describe, expect, it } from 'vitest';
import type { Range } from '../src/lib/sw/api';
import {
  CLIP_LENGTHS, clipFileName, clipFits, clipLengthState, clipRange, exportPath, exportQuery, leftOutUs, parseGaps, refusal, refusalText, safeFileName,
  saveClip, snapshotFileName, type ExportAbility, type ExportAnswer, type SaveDeps, type SaveRequest,
} from '../src/ui/camera-save';
import { localDateTimeToUtcUs } from '../src/ui/timeline/timezone';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';

const tz = 'Europe/London';
const at = (day: number, hour: number, minute = 0, second = 0) => localDateTimeToUtcUs({ year: 2026, month: 12, day }, hour, minute, second, tz);
const NOW = at(15, 14);
const limits = { export_max_duration_us: HOUR_US, export_max_bytes: 4_294_967_296, export_max_gaps: 128, playback_max_duration_us: 7 * 24 * HOUR_US };
const skipping: ExportAbility = { skipGaps: true, limits };
const plain: ExportAbility = { skipGaps: false, limits };

describe('the clip range', () => {
  it('centres the clip on the playhead', () => {
    const t = at(15, 11, 44, 30);
    expect(CLIP_LENGTHS.map((l) => clipRange(t, l.us, NOW, { mainUs: null }))).toEqual([
      { start_us: t - 15 * SEC_US, end_us: t + 15 * SEC_US },
      { start_us: t - MIN_US, end_us: t + MIN_US },
      { start_us: t - 5 * MIN_US, end_us: t + 5 * MIN_US },
    ]);
  });

  it('ends at now rather than after it (from live, the last 30 s)', () => {
    expect(clipRange(NOW, 30 * SEC_US, NOW, { mainUs: null })).toEqual({ start_us: NOW - 30 * SEC_US, end_us: NOW });
    expect(clipRange(NOW - 5 * SEC_US, 2 * MIN_US, NOW, { mainUs: null })).toEqual({ start_us: NOW - 2 * MIN_US, end_us: NOW });
  });

  it('starts at the main stream’s oldest footage rather than before it, and is cut at now when both cannot hold', () => {
    const oldest = at(15, 9, 30);
    expect(clipRange(oldest + 10 * SEC_US, 2 * MIN_US, NOW, { mainUs: oldest })).toEqual({ start_us: oldest, end_us: oldest + 2 * MIN_US });
    expect(clipRange(NOW, 10 * MIN_US, NOW, { mainUs: NOW - MIN_US })).toEqual({ start_us: NOW - MIN_US, end_us: NOW });
  });

  it('goes by the main stream’s oldest footage, not an older sub stream’s (a clip is of the main stream)', () => {
    const subOldest = at(15, 8, 0);
    const mainOldest = at(15, 9, 30);
    // From the screen's knownOldest: anyUs is the older of the two, mainUs the main stream's.
    expect(clipRange(at(15, 9, 0), 2 * MIN_US, NOW, { anyUs: subOldest, mainUs: mainOldest } as { mainUs: number | null }))
      .toEqual({ start_us: mainOldest, end_us: mainOldest + 2 * MIN_US });
  });
});

describe('the export request', () => {
  const range = { start_us: at(15, 11, 44, 2), end_us: at(15, 11, 44, 32) };
  it('asks for the main stream over the range, with gaps=skip only when the server advertises it', () => {
    expect(exportQuery(range, skipping)).toEqual({ stream: 'main', ...range, gaps: 'skip' });
    expect(exportQuery(range, plain)).toEqual({ stream: 'main', ...range });
    expect(exportPath('a b/c', exportQuery(range, skipping)))
      .toBe(`/v0/cameras/a%20b%2Fc/export?stream=main&start_us=${range.start_us}&end_us=${range.end_us}&gaps=skip`);
    expect(exportPath('cam', exportQuery(range, plain))).toBe(`/v0/cameras/cam/export?stream=main&start_us=${range.start_us}&end_us=${range.end_us}`);
  });

  it('offers a length only when it fits the limits: the duration plain, the playback span when skipping gaps', () => {
    const tight: ExportAbility = { skipGaps: false, limits: { ...limits, export_max_duration_us: 2 * MIN_US } };
    expect(CLIP_LENGTHS.map((l) => clipFits(l.us, tight))).toEqual([true, true, false]);
    expect(CLIP_LENGTHS.map((l) => clipFits(l.us, { ...tight, skipGaps: true }))).toEqual([true, true, true]);
    expect(clipFits(10 * MIN_US, { skipGaps: true, limits: { ...limits, export_max_duration_us: MIN_US, playback_max_duration_us: 5 * MIN_US } })).toBe(false);
    // Skipping gaps the span cap applies by itself, even when the duration limit is the larger.
    expect(clipFits(10 * MIN_US, { skipGaps: true, limits: { ...limits, export_max_duration_us: HOUR_US, playback_max_duration_us: 5 * MIN_US } })).toBe(false);
    expect(clipFits(10 * MIN_US, { skipGaps: false, limits: { ...limits, export_max_duration_us: HOUR_US, playback_max_duration_us: 5 * MIN_US } })).toBe(true);
  });
});

describe('a clip length’s state', () => {
  const gone = { kind: 'unavailable', reason: 'This footage is no longer kept' };
  it('goes by the same check as Save event: off when main footage is known to be absent, or none is left before now', () => {
    const at = NOW - 10 * MIN_US;
    // The main stream known absent (the mirror has sub footage only): every length is off, and nothing is asked.
    for (const length of CLIP_LENGTHS) expect(clipLengthState(at, length.us, NOW, { mainUs: null, mainAbsent: true }, skipping)).toEqual(gone);
    // The oldest main footage after now (retention has taken it all): off.
    expect(clipLengthState(at, 30 * SEC_US, NOW, { mainUs: NOW + SEC_US, mainAbsent: false }, skipping)).toEqual(gone);
    // Otherwise the clip's range, as Save clip has it (moved to the oldest main footage, cut at now).
    expect(clipLengthState(at, 30 * SEC_US, NOW, { mainUs: null, mainAbsent: false }, skipping))
      .toEqual({ kind: 'ready', range: clipRange(at, 30 * SEC_US, NOW, { mainUs: null }) });
    expect(clipLengthState(at, 2 * MIN_US, NOW, { mainUs: at, mainAbsent: false }, skipping))
      .toEqual({ kind: 'ready', range: { start_us: at, end_us: at + 2 * MIN_US } });
  });

  it('is off as too long when the length does not fit the server’s limits, wherever it is', () => {
    const tight: ExportAbility = { skipGaps: false, limits: { ...limits, export_max_duration_us: 2 * MIN_US } };
    expect(clipLengthState(NOW, 10 * MIN_US, NOW, { mainUs: null, mainAbsent: false }, tight))
      .toEqual({ kind: 'unavailable', reason: 'Longer than this server saves in one clip' });
    expect(clipLengthState(NOW, 2 * MIN_US, NOW, { mainUs: null, mainAbsent: false }, tight).kind).toBe('ready');
  });
});

describe('X-Gaps', () => {
  it('reads start-end pairs, comma-separated, and adds up what they left out', () => {
    expect(parseGaps('')).toEqual([]);
    expect(parseGaps(null)).toEqual([]);
    const gaps = parseGaps('100-200, 1000-61000,bad,5-5');
    expect(gaps).toEqual([{ start_us: 100, end_us: 200 }, { start_us: 1000, end_us: 61000 }]);
    expect(leftOutUs(gaps)).toBe(60_100);
  });
});

describe('file names', () => {
  it('name a snapshot and a clip by the camera and the time, in the server’s zone', () => {
    expect(snapshotFileName('Front porch', at(15, 11, 44, 2) + 250_000, tz)).toBe('Front porch 2026-12-15 11-44-02.png');
    expect(clipFileName('Front porch', at(15, 11, 44, 2), tz)).toBe('Front porch 2026-12-15 11-44-02.mp4');
  });

  it('leave out what a file system refuses', () => {
    expect(safeFileName('Back/door: "east" *2*')).toBe('Back-door- -east- -2-');
    expect(safeFileName('..hidden')).toBe('hidden');
    expect(safeFileName('  ')).toBe('Camera');
  });
});

/** A server for the save flow: answers by the request's range, records what was asked and downloaded. */
function server(answer: (range: Range) => ExportAnswer) {
  const asked: string[] = [];
  const downloads: { path: string; fileName: string }[] = [];
  const deps: SaveDeps = {
    check: async (query) => {
      asked.push(exportPath('cam-1', query));
      return answer({ start_us: query.start_us, end_us: query.end_us });
    },
    download: (path, fileName) => downloads.push({ path, fileName }),
  };
  return { deps, asked, downloads };
}
const ok = (headers: Record<string, string>): ExportAnswer => ({ kind: 'ok', header: (name) => headers[name] ?? null });
const refused = (status: number, code: string | null = null, changeUs: number | null = null): ExportAnswer => ({ kind: 'refused', status, code, changeUs });

describe('save clip', () => {
  const range = { start_us: at(15, 11, 44, 2), end_us: at(15, 11, 46, 2) };
  const request: SaveRequest = { cameraId: 'cam-1', cameraName: 'Front porch', range, ability: skipping, nowUs: NOW, timeZone: tz };

  it('checks the export, then hands it to the browser under the camera’s name and the exported start', async () => {
    const s = server(() => ok({ 'X-Gaps': '', 'X-Start-Us': String(range.start_us - 400_000), 'X-End-Us': String(range.end_us) }));
    const outcome = await saveClip(s.deps, request);
    const path = `/v0/cameras/cam-1/export?stream=main&start_us=${range.start_us}&end_us=${range.end_us}&gaps=skip`;
    expect(s.asked).toEqual([path]);
    expect(s.downloads).toEqual([{ path, fileName: 'Front porch 2026-12-15 11-44-01.mp4' }]);
    expect(outcome).toEqual({ kind: 'saving', text: 'Saving Front porch 11:44:01–11:46:02 · MP4', fileName: 'Front porch 2026-12-15 11-44-01.mp4', gaps: [] });
  });

  it('says what X-Gaps left out', async () => {
    const gap = `${range.start_us + 10 * SEC_US}-${range.start_us + 82 * SEC_US}`;
    const s = server(() => ok({ 'X-Gaps': gap, 'X-Start-Us': String(range.start_us), 'X-End-Us': String(range.end_us) }));
    const outcome = await saveClip(s.deps, request);
    expect(outcome.text).toBe('Saving Front porch 11:44:02–11:46:02 · MP4 · 1 minute 12 seconds with no recording left out');
  });

  it('names the day of a clip that is not today’s', async () => {
    const yesterday = { start_us: at(14, 23, 59, 40), end_us: at(15, 0, 0, 10) };
    const s = server(() => ok({ 'X-Start-Us': String(yesterday.start_us), 'X-End-Us': String(yesterday.end_us) }));
    expect((await saveClip(s.deps, { ...request, range: yesterday, ability: plain })).text).toBe('Saving Front porch Yesterday 23:59:40–00:00:10 · MP4');
    expect(s.asked[0]).not.toContain('gaps=');
  });

  it.each([
    { name: '409 range_gap, skipping gaps', answer: refused(409, 'range_gap'), ability: skipping, text: 'Nothing was recorded in 11:44:02–11:46:02.' },
    { name: '409 range_gap, plain', answer: refused(409, 'range_gap'), ability: plain, text: 'This clip has a gap in the recording, and this server cannot leave gaps out of a clip. Try a shorter clip.' },
    { name: '410', answer: refused(410, 'expired'), ability: skipping, text: 'Part of this clip is no longer on the server: older footage was removed to make room.' },
    { name: '413, skipping gaps', answer: refused(413, 'too_large'), ability: skipping, text: 'This clip is too large for one file: the server saves at most 1 hour of video or 4.3 GB, with at most 128 gaps left out. Try a shorter clip.' },
    { name: '413, plain', answer: refused(413, 'too_large'), ability: plain, text: 'This clip is too large for one file: the server saves at most 1 hour of video or 4.3 GB. Try a shorter clip.' },
    { name: '413 with a small byte limit', answer: refused(413, 'too_large'), ability: { skipGaps: false, limits: { ...limits, export_max_bytes: 250_000 } }, text: 'This clip is too large for one file: the server saves at most 1 hour of video or 250 kB. Try a shorter clip.' },
    { name: '429', answer: refused(429, 'rate_limited'), ability: skipping, text: 'Another clip is still being saved. Try again when it has finished.' },
    { name: '429 moments after this screen’s last clip', answer: refused(429, 'rate_limited'), ability: skipping, askedMomentsAgo: true, text: 'The last clip was asked for moments ago. Try again in a few seconds, or when its download has finished.' },
    { name: '403', answer: refused(403, 'forbidden'), ability: skipping, text: 'This device may not save recordings of this camera.' },
    { name: '404: the camera removed since', answer: refused(404, 'not_found'), ability: skipping, text: 'Front porch was removed, so this clip can’t be saved.' },
    { name: '409 camera_disabled', answer: refused(409, 'camera_disabled'), ability: skipping, text: 'Front porch was disabled, so this clip can’t be saved.' },
    { name: 'unreachable', answer: { kind: 'unreachable' } as ExportAnswer, ability: skipping, text: 'The server could not be reached. The clip was not saved.' },
    { name: 'anything else', answer: refused(500, null), ability: skipping, text: 'The clip could not be saved (the server answered 500).' },
  ] as { name: string; answer: ExportAnswer; ability: ExportAbility; askedMomentsAgo?: boolean; text: string }[])('says why not on $name, and downloads nothing', async ({ answer, ability, askedMomentsAgo, text }) => {
    const s = server(() => answer);
    expect(await saveClip(s.deps, { ...request, ability, askedMomentsAgo })).toEqual({ kind: 'failed', text, offer: null });
    expect(s.downloads).toEqual([]);
    expect(refusalText(answer as Exclude<ExportAnswer, { kind: 'ok' }>, { ...request, ability, askedMomentsAgo })).toBe(text);
  });

  it('on 409 format_change offers the clip up to the change the refusal names, and asks nothing more', async () => {
    const change = range.start_us + 68 * SEC_US;
    // Eight runs after the change would have used up the old six tries before reaching it; the refusal names it.
    const s = server((r) => (r.end_us > change ? refused(409, 'format_change', change) : ok({})));
    const outcome = await saveClip(s.deps, request);
    expect(outcome).toEqual({
      kind: 'failed', offer: { start_us: range.start_us, end_us: change },
      text: 'This clip crosses a change in the camera’s video format, so it cannot be saved as one file. Save the part before it, 11:44:02–11:45:10?',
    });
    // One HEAD: an accepted one would hold this device's export slot for its GET for 10 s.
    expect(s.asked).toHaveLength(1);
    expect(s.downloads).toEqual([]);
    // Saving the offer saves that part.
    const part = await saveClip(s.deps, { ...request, range: outcome.kind === 'failed' ? outcome.offer! : range });
    expect(part.kind).toBe('saving');
    expect(s.downloads[0].path).toContain(`end_us=${change}`);
  });

  it('on 409 format_change with no change point, or one outside the clip, offers nothing', async () => {
    for (const change of [null, range.start_us, range.end_us, range.end_us + SEC_US]) {
      const s = server(() => refused(409, 'format_change', change));
      expect(await saveClip(s.deps, request)).toEqual({
        kind: 'failed', offer: null, text: 'This clip crosses a change in the camera’s video format, so it cannot be saved as one file.',
      });
      expect(s.asked).toHaveLength(1);
    }
  });

  it('reads a refusal’s code and change point from the HEAD’s headers', () => {
    const headers = (h: Record<string, string>) => (name: string) => h[name] ?? null;
    expect(refusal(409, headers({ 'X-Error-Code': 'format_change', 'X-Format-Change-Us': '1797399677000000' })))
      .toEqual({ kind: 'refused', status: 409, code: 'format_change', changeUs: 1797399677000000 });
    expect(refusal(409, headers({ 'X-Error-Code': 'range_gap' }))).toEqual({ kind: 'refused', status: 409, code: 'range_gap', changeUs: null });
    expect(refusal(409, headers({ 'X-Error-Code': 'format_change', 'X-Format-Change-Us': 'soon' }))).toMatchObject({ changeUs: null });
    expect(refusal(503, headers({}))).toEqual({ kind: 'refused', status: 503, code: null, changeUs: null });
  });
});
