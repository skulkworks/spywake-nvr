// What an open camera says. The apps have the same words, and both are held to one file (`OpenCameraTests` in SpywakeKit).
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { Health, StreamState } from '../src/lib/sw/api';
import { boxesChip, holdWords } from '../src/ui/boxes';
import { overlayChip } from '../src/ui/camera-dock';
import { moreItems, type MoreMenu } from '../src/ui/camera-more';
import { disabledPageText, EVENT_NOT_HERE, gonePageText, MAKE_ACTIVE, removedPageText, SEE_EVENTS } from '../src/ui/camera-page';
import { playbackMessage, type PlaybackView } from '../src/ui/camera-playback';
import { eventItemText, saveHeading, snapshotItems } from '../src/ui/camera-save';
import { cameraReadoutLines } from '../src/ui/camera-readout';
import { backTarget, keyAction, screenState, toggleName } from '../src/ui/camera-screen';
import { holdMenu, holdStepLabel } from '../src/ui/camera-transport';
import { streamChoices, streamNoteWords, streamShown, type ChipNote, type KeptNote } from '../src/ui/stream-note';

type LiveCase = {
  who: string; state: StreamState; since: number; last: number | null; reason?: string; pictured: boolean; arriving: boolean;
  headline: string | null; detail: string | null; note: string | null;
};
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/open-camera.json', import.meta.url), 'utf8')) as {
  now: number; zone: string; camera: string;
  recorded: { at: number; words: string; phone: string }[];
  live: LiveCase[];
  messages: { kind: 'gap' | 'before-oldest' | 'failed'; at?: number; next?: number | null; oldest?: number; error?: string; headline: string; detail: string }[];
  gone: {
    disabled: { is: string; was: string; detail: string }; removed: { was: string; detail: string }; events: string; settings: string;
    noAccess: { headline: string; detail: string };
    left: { cases: { who: string; admin: boolean; grant: [boolean, boolean] | null; says: 'removed' | 'noAccess' }[] };
    eventLink: { headline: string; detail: string }; cameraLink: string;
  };
  held: { who: string; held: number; boxes: number; cap: number; line: number | null; menu: string; figures: string }[];
  boxes: { who: string; paused: boolean; failed: boolean; unaligned: boolean; live: boolean; playing: boolean; speed: number; behind: number | null; text: string | null; title: string | null }[];
  stream: {
    choices: { main: string; sub: string; onMain: string; onSub: string };
    notes: { kind: 'slow' | 'kept' | 'remembered' | 'codec'; late?: number; text: string; chip: string | null; actions: string[] }[];
  };
  escape: { open: string[]; step: string }[];
  jumps: { lengths: string[]; previous: string; next: string };
  save: { heading: string; events: { start: number; end: number | null; text: string }[]; snapshot: string; withBoxes: string; withoutBoxes: string; still: string; whole: string };
  names: { timeline: string[]; events: string[]; back: string; keys: string };
};
const { now, zone } = shared;

describe('an open camera', () => {
  it.each(shared.recorded)('says which day a recording is from: $words', ({ at, words, phone }) => {
    const chip = overlayChip({ chip: 'Live', tone: 'live', pulse: false }, { timeUs: at, nowUs: now, timeZone: zone });
    expect([chip.recorded!.spoken, chip.text]).toEqual([words, phone]);
  });

  it.each(shared.live)('says what is wrong with it: $who', (each) => {
    const ago = (seconds: number | null) => (seconds === null ? null : now - seconds * 1_000_000);
    const stream = { state: each.state, since_us: ago(each.since), last_picture_us: ago(each.last), offline_reason: each.reason ?? null, warnings: [], probe: {} };
    const health = { streams: { main: stream, sub: { ...stream, state: 'disabled' } } } as unknown as Health;
    const screen = screenState({
      signedIn: true, catalogLoaded: true, camera: { name: shared.camera, enabled: true }, health, now: now / 1000, timeZone: zone,
      pictured: each.pictured, arriving: each.arriving,
    });
    expect({ headline: screen.headline, detail: screen.detail, note: screen.note }).toEqual({ headline: each.headline, detail: each.detail, note: each.note });
  });

  it.each(shared.messages)('says why there is no recording: $detail', ({ kind, at, next, oldest, error, headline, detail }) => {
    const view = { kind, gap: kind === 'gap' ? { atUs: at, nextUs: next, playing: false } : null, oldestUs: oldest ?? null, error, heldUs: null } as unknown as PlaybackView;
    expect(playbackMessage(view, now, zone)).toMatchObject({ headline, detail });
  });

  it('says that it was disabled or removed, and where to go from there', () => {
    const { gone, camera } = shared;
    const page = (changed: boolean) => disabledPageText({ cameraId: 'garden', name: camera, changed, admin: true, playback: true });
    expect([page(false).headline, page(true).headline, page(true).detail]).toEqual([gone.disabled.is, gone.disabled.was, gone.disabled.detail]);
    expect(removedPageText(camera)).toEqual({ headline: gone.removed.was, detail: gone.removed.detail });
    expect([SEE_EVENTS, MAKE_ACTIVE, EVENT_NOT_HERE]).toEqual([gone.events, gone.settings, gone.eventLink]);
    const missing = screenState({ signedIn: true, catalogLoaded: true, camera: undefined, health: undefined, now: 0, timeZone: zone, pictured: false, arriving: false });
    expect(missing.headline).toBe(gone.cameraLink);
  });

  // 30 December 2026: a viewer whose access was taken away was told that the camera was removed.
  it.each(shared.gone.left.cases)('says of a camera that left, to $who: $says', ({ admin, grant, says }) => {
    const { gone, camera } = shared;
    const session = { role: admin ? 'admin' : 'viewer', grants: grant ? [{ camera_id: 'garden', live: grant[0], playback: grant[1] }] : [] };
    const words = says === 'removed' ? { headline: gone.removed.was, detail: gone.removed.detail } : gone.noAccess;
    expect(gonePageText(camera, 'garden', true, session)).toEqual(words);
    // Not before the grants are read again.
    expect(gonePageText(camera, 'garden', false, session)).toBeNull();
  });

  it.each(shared.boxes)('says why boxes are missing: $who', ({ paused, failed, unaligned, live, playing, speed, behind, text, title }) => {
    const chip = boxesChip({ boxes: true, paused, failed, unaligned, live, playing, speedQuarters: speed, behindUs: behind });
    expect([chip?.text ?? null, chip?.title ?? null]).toEqual([text, title]);
  });

  it('names its streams 4K, HD and SD, and says why it shows the one it shows', () => {
    const { choices, notes } = shared.stream;
    expect({ ...streamChoices('4K', 'SD'), onMain: streamShown('main', '4K'), onSub: streamShown('sub', 'SD') }).toEqual(choices);
    for (const { kind, late, text, chip, actions } of notes) {
      const note: ChipNote | KeptNote = kind === 'slow' ? { kind, latePercent: late! }
        : kind === 'codec' ? { kind, stream: 'main', codec: 'hevc', width: 3840, height: 2160, other: 'sub', otherCodec: null, cause: 'browser' }
        : { kind: 'kept', profile: 'sub', remembered: kind === 'remembered' };
      const words = streamNoteWords(note, shared.camera, { width: 3840, height: 2160 }, { width: 640, height: 360 });
      expect({ text: words.text, chip: words.chip, actions: words.actions.map((each) => each.label) })
        .toEqual({ text: text.replace('{device}', 'browser'), chip, actions });
    }
  });

  it.each(shared.escape)('Esc takes one step at a time: $step', ({ open, step }) => {
    const has = (what: string) => open.includes(what);
    expect(keyAction({
      key: 'Escape', repeat: false, signedIn: true, inDialog: false, allowed: true,
      selecting: has('selecting'), enhanced: has('enhanced'), areaOn: has('area'), talkOpen: has('talk'), zoomed: has('zoom'), panelUp: has('timeline'), eventsUp: has('events'),
    })).toBe(step);
  });

  it('has the same words behind the 30 second buttons and in the Save menu', () => {
    const { jumps, save } = shared;
    for (const direction of [-1, 1] as const) expect(holdMenu(direction).map((each) => each.label)).toEqual(jumps.lengths);
    expect([holdStepLabel(-1), holdStepLabel(1)]).toEqual([jumps.previous, jumps.next]);
    expect(saveHeading('22:40:12')).toBe(save.heading);
    for (const { start, end, text } of save.events) expect(eventItemText({ startUs: start, endUs: end }, now, zone)).toBe(text);
    const labels = (still: boolean, boxesOn: boolean) => snapshotItems({ still, detects: true, boxesOn }).map((each) => each.label);
    expect([labels(false, false), labels(false, true), labels(true, false)])
      .toEqual([[save.snapshot, save.withBoxes], [save.snapshot, save.withoutBoxes], [save.still]]);
    expect(snapshotItems({ still: false, detects: false, boxesOn: false })).toHaveLength(1);
    // Zoomed in, those save the part on the screen, and there is one more for all of it.
    for (const more of [{}, { still: true }, { enhanced: true }]) {
      const input = { still: false, detects: true, boxesOn: true, ...more };
      expect(snapshotItems({ ...input, zoomed: true })).toEqual([...snapshotItems(input), { label: save.whole, boxes: true, whole: true }]);
    }
  });

  it('names its buttons by what they do', () => {
    const { names } = shared;
    expect([false, true].map((on) => toggleName('timeline', on))).toEqual(names.timeline);
    expect([false, true].map((on) => toggleName('events', on))).toEqual(names.events);
    expect(backTarget('grid').label).toBe(names.back);
    const nothing: MoreMenu = {
      stream: null, boxes: null, areaSearch: null, snapshot: null, speed: null, similar: null, step: null, resetZoom: null, previousCamera: null, nextCamera: null,
      settingsHref: null, copySettingsLink: null, performance: null, fullScreen: null, back: null, keys: () => {},
    };
    expect(moreItems(nothing).map((each) => each.label)).toEqual([names.keys]);
  });

  // 30 December 2026: the back button shared its look with the gear, and went with it.
  it('keeps the back button round, and a recording’s day out of what ticks', () => {
    const screen = readFileSync(new URL('../src/ui/CameraScreen.svelte', import.meta.url), 'utf8');
    expect(/\n  \.back \{([^}]*)\}/.exec(screen)?.[1]).toMatch(/width: var\(--row-h\);[\s\S]*border-radius: var\(--sw-r-pill\);[\s\S]*background: var\(--sw-glass-strong\)/);
    expect(screen).toMatch(/recorded-day">[^\n]*<\/span>\{\/if\}<span data-ticks>/);
  });
});

it('says what live is held for, the boxes or a slow connection', () => {
  const figures = { exact: '', profile: 'main', fallback: false, codec: '', fps: '', mbps: '', late: '', lateWarn: false, dropped: '', droppedWarn: false } as unknown as Parameters<typeof cameraReadoutLines>[0];
  for (const { who, held, boxes, cap, line, menu, figures: words } of shared.held) {
    expect(holdWords(boxes, cap, line), who).toBe(menu);
    const [, , , last] = cameraReadoutLines(figures, { us: held, targetUs: held, neededUs: boxes, capUs: cap, lineUs: line });
    expect(last.map(({ text }) => text).join(' · '), who).toBe(words);
  }
});
