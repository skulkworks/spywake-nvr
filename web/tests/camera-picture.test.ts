import { get } from 'svelte/store';
import { describe, expect, it, vi } from 'vitest';
import { CameraPicture, READ_EVERY_MS, STOPPED_AFTER_MS, type PictureReport } from '../src/ui/camera-picture';
import type { TilePlace } from '../src/lib/sw/decoder';
import type { StreamsHealth } from '../src/ui/grid-pictures';
import { measuredHold } from '../src/ui/measured-hold';
import { holdHelp } from '../src/ui/settings/device-page';
import { FakeClient, FakeClock } from './camera-fakes';

const canvas = () => ({}) as HTMLCanvasElement;

function picture(visible = true) {
  const clock = new FakeClock();
  const clients: FakeClient[] = [];
  const reports: PictureReport[] = [];
  const view = new CameraPicture('cam', {
    visible, clock,
    open: (id) => {
      expect(id).toBe('cam');
      const client = new FakeClient();
      clients.push(client);
      return client;
    },
    changed: (report) => reports.push(report),
  });
  return { clock, clients, reports, view };
}

describe('the camera screen’s one live view', () => {
  it('opens one view on the canvas, closes it when the canvas goes, and leaves no timer or listener', () => {
    const { clock, clients, view } = picture();
    const detach = view.attach(canvas());
    expect(clients).toHaveLength(1);
    clients[0].draw();
    expect(clock.pending).toBe(1);
    detach();
    expect(clients[0].closed).toBe(true);
    expect(clients[0].listening).toBe(0);
    expect(clock.pending).toBe(0);
    expect(view.readout()).toMatchObject({ started: false, pictured: false, timers: 0, stats: null });
  });

  it('stops on the picture there is, and lets its pixels go only while it is stopped', async () => {
    const { clients, view } = picture();
    const detach = view.attach(canvas());
    clients[0].draw();
    let there = true;
    const letGo = vi.fn();
    Object.assign(clients[0], { held: async () => (there ? { ptsUs: 7, width: 3840, height: 2160, cut: null } : null), letGo });
    expect(await view.hold()).toMatchObject({ ptsUs: 7 });
    expect(view.readout()).toMatchObject({ inUse: false, paused: true });
    view.letGo();
    expect(letGo).toHaveBeenCalledTimes(1);
    view.setInUse(true);
    view.letGo();
    expect(letGo).toHaveBeenCalledTimes(1);
    // Without one it goes on.
    there = false;
    expect(await view.hold()).toBeNull();
    expect(view.readout()).toMatchObject({ inUse: true, paused: false });
    detach();
  });

  it('says neither stream can be played before any picture, keeps it in the report, and clears it when the view says so', () => {
    const { clients, reports, view } = picture();
    const detach = view.attach(canvas());
    const streams = [
      { stream: 'main', codec: 'hevc', width: 3840, height: 2160, cause: 'browser' },
      { stream: 'sub', codec: 'avc', width: 640, height: 360, cause: 'decoder' },
    ] as const;
    clients[0].unplayable(streams);
    expect(view.current).toMatchObject({ pictured: false, unplayable: streams });
    expect(reports).toHaveLength(1);
    // The view's own note of it is not the chip's.
    clients[0].current = { note: { kind: 'unplayable', streams } };
    clients[0].draw(1);
    expect(view.current).toMatchObject({ pictured: true, note: null, unplayable: streams });
    clients[0].unplayable(null);
    expect(view.current.unplayable).toBeNull();
    detach();
    expect(view.current.unplayable).toBeNull();
  });

  it('runs no timer before its first picture, and reads the counters once a second after it', () => {
    const { clock, clients, view } = picture();
    view.attach(canvas());
    clock.advance(30_000);
    expect(clock.pending).toBe(0);
    clients[0].draw();
    expect(clock.pending).toBe(1);
    clock.advance(10 * READ_EVERY_MS);
    expect(clock.pending).toBe(1);
  });

  it('says LIVE while pictures arrive, stopped 3 s after the last one, and live again when they return', () => {
    const { clock, clients, reports, view } = picture();
    view.attach(canvas());
    clients[0].draw(1, 3840, 2160);
    expect(view.current).toEqual({ pictured: true, arriving: true, stream: '4K', size: { width: 3840, height: 2160 },
      profile: null, boxesNeedUs: 0, boxesCapUs: 400_000, boxesBehindUs: null, boxesMeasured: false, lineNeedUs: null, note: null, unplayable: null });
    for (let i = 0; i < 5; i++) {
      clients[0].draw(15);
      clock.advance(READ_EVERY_MS);
    }
    expect(view.current.arriving).toBe(true);
    clock.advance(STOPPED_AFTER_MS);
    expect(view.current.arriving).toBe(false);
    expect(view.current.pictured).toBe(true);
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(view.current.arriving).toBe(true);
    // Told only when something changed: first picture, stopped, arriving again.
    expect(reports.map((r) => r.arriving)).toEqual([true, false, true]);
  });

  it('says which stream is on screen and how far behind its boxes are, told only when that changes', () => {
    const { clock, clients, reports, view } = picture();
    view.attach(canvas());
    clients[0].current = { profile: 'main', boxHold: { us: 0, targetUs: 220_000, neededUs: 220_000, capUs: 400_000, behindUs: null, measured: false, lineUs: null } };
    clients[0].draw(1);
    expect(view.current).toMatchObject({ profile: 'main', boxesNeedUs: 220_000, boxesBehindUs: null });
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(reports).toHaveLength(1);
    clients[0].current = { ...clients[0].current, boxHold: { us: 200_000, targetUs: 200_000, neededUs: 550_000, capUs: 200_000, behindUs: 550_000, measured: false, lineUs: null } };
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(view.current).toMatchObject({ boxesNeedUs: 550_000, boxesCapUs: 200_000, boxesBehindUs: 550_000 });
    expect(reports).toHaveLength(2);
  });

  it('gives Settings → This device the hold this view uses, and only once it is measured', () => {
    const { clock, clients, view } = picture();
    view.attach(canvas());
    // Timing's estimate alone: the row keeps saying about 0.2 s.
    clients[0].current = { profile: 'main', boxHold: { us: 0, targetUs: 300_000, neededUs: 300_000, capUs: 400_000, behindUs: null, measured: false, lineUs: null } };
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(holdHelp(get(measuredHold))).toContain(', about 0.2 s.');
    // Measured from arrivals, needing 0.35 s where the view can buffer 0.12 s: the row says what the view holds.
    clients[0].current = { ...clients[0].current, boxHold: { us: 120_000, targetUs: 120_000, neededUs: 350_000, capUs: 120_000, behindUs: null, measured: true, lineUs: null } };
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(holdHelp(get(measuredHold))).toContain(', now 0.12 s.');
  });

  it('carries the view’s note on why it shows its stream, told once while it holds, and passes on Try 4K again and the kept stream', () => {
    const { clock, clients, reports, view } = picture();
    view.attach(canvas());
    clients[0].current = { profile: 'sub', note: { kind: 'stepped-down', latePercent: 14 } };
    clients[0].draw(1, 640, 360);
    expect(view.current.note).toEqual({ kind: 'stepped-down', latePercent: 14 });
    const first = view.current.note;
    clients[0].current = { ...clients[0].current, note: { kind: 'stepped-down', latePercent: 14 } };
    clients[0].draw(1, 640, 360);
    clock.advance(READ_EVERY_MS);
    expect(view.current.note).toBe(first);
    expect(reports).toHaveLength(1);
    view.tryMain();
    view.keep('sub');
    view.keep(undefined);
    expect(clients[0].calls.slice(-3)).toEqual(['try-main 0', 'select 0 sub', 'select 0 usual']);
    clients[0].current = { ...clients[0].current, profile: 'main', note: null };
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(view.current.note).toBeNull();
    expect(reports.map((r) => r.note?.kind ?? null)).toEqual(['stepped-down', null]);
  });

  it('names the stream on screen from the picture’s size as the view reports it, and follows a change', () => {
    const { clock, clients, reports, view } = picture();
    view.attach(canvas());
    clients[0].draw(1, 640, 360);
    expect(view.current.stream).toBe('SD');
    clients[0].draw(1, 1920, 1080);
    clock.advance(READ_EVERY_MS);
    expect(view.current.stream).toBe('HD');
    expect(reports.map((r) => r.stream)).toEqual(['SD', 'HD']);
  });

  it('pauses the view in a hidden tab, reads nothing then, and resumes it when shown', () => {
    const { clock, clients, view } = picture();
    view.attach(canvas());
    clients[0].draw();
    view.setVisible(false);
    expect(clients[0].calls).toContain('pause 0');
    expect(clock.pending).toBe(0);
    expect(view.readout().paused).toBe(true);
    clock.advance(60_000);
    view.setVisible(true);
    expect(clients[0].calls.at(-1)).toBe('resume 0');
    expect(view.readout().paused).toBe(false);
    // Shown again, pictures have their moment to return before they count as stopped.
    expect(view.current.arriving).toBe(true);
    clock.advance(STOPPED_AFTER_MS - READ_EVERY_MS);
    expect(view.current.arriving).toBe(true);
  });

  const streams = (main: string, sub = main) => ({ main: { state: main }, sub: { state: sub } }) as unknown as StreamsHealth;

  it('pictures stopped before the tab was hidden stay stopped when it shows, until a new picture is drawn', () => {
    const { clock, clients, reports, view } = picture();
    view.setHealth(streams('live'));
    view.attach(canvas());
    clients[0].draw(1);
    clock.advance(STOPPED_AFTER_MS);
    expect(view.current.arriving).toBe(false);
    view.setVisible(false);
    clock.advance(5_000);
    const told = reports.length;
    view.setVisible(true);
    for (let i = 0; i < 5; i++) {
      clock.advance(READ_EVERY_MS);
      expect(view.current.arriving).toBe(false);
    }
    expect(reports.slice(told).some((report) => report.arriving)).toBe(false);
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(view.current.arriving).toBe(true);
  });

  it.each([
    ['turned off', streams('disabled')],
    ['offline', streams('offline')],
    ['gone from health', undefined],
  ] as const)('a camera %s while the tab was hidden is stopped as soon as it shows, until a new picture is drawn', (_, after) => {
    const { clock, clients, reports, view } = picture();
    view.setHealth(streams('live'));
    view.attach(canvas());
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(view.current.arriving).toBe(true);
    view.setVisible(false);
    view.setHealth(after);
    clock.advance(1_000);
    const told = reports.length;
    view.setVisible(true);
    expect(view.current.arriving).toBe(false);
    clock.advance(2 * READ_EVERY_MS);
    expect(reports.slice(told).some((report) => report.arriving)).toBe(false);
    clients[0].draw(1);
    clock.advance(READ_EVERY_MS);
    expect(view.current.arriving).toBe(true);
  });

  it('opens once the tab shows when it was hidden', () => {
    const { clients, view } = picture(false);
    view.attach(canvas());
    expect(clients).toHaveLength(0);
    view.setVisible(true);
    expect(clients).toHaveLength(1);
    expect(clients[0].calls).toEqual([]);
  });

  it('passes health to the view, the latest given before it opened and each change after', () => {
    const { clients, view } = picture();
    const first = { main: {}, sub: {} } as unknown as StreamsHealth;
    const second = { main: {}, sub: {} } as unknown as StreamsHealth;
    view.setHealth(first);
    view.attach(canvas());
    expect(clients[0].health).toEqual([first]);
    view.setHealth(first);
    view.setHealth(second);
    expect(clients[0].health).toEqual([first, second]);
  });

  it('passes the latest text insets to the client on attach and replacement', () => {
    const setTextInsets = vi.fn();
    const view = new CameraPicture('cam', { visible: true,
      open: () => Object.assign(new FakeClient(), { setTextInsets }) });
    const initial = { top: 10, right: 0, bottom: 0, left: 0 };
    view.setTextInsets(initial);
    view.attach(canvas());
    expect(setTextInsets).toHaveBeenLastCalledWith(initial);
    const updated = { ...initial, bottom: 20 };
    view.setTextInsets(updated);
    view.attach(canvas());
    expect(setTextInsets.mock.calls).toEqual([[initial], [updated], [updated]]);
    view.dispose();
  });

  it('tells the view nothing it already knows: each message draws the picture again', () => {
    const told = { setTextInsets: vi.fn(), place: vi.fn() };
    const view = new CameraPicture('cam', { visible: true, open: () => Object.assign(new FakeClient(), told) });
    const place = (level = 1): TilePlace => ({ size: { width: 1600, height: 900, ratio: 2, css: { width: 800, height: 450 } }, view: { x: 0, y: 0, w: 1 / level, h: 1 / level }, picture: { width: 1600, height: 900 }, marks: true });
    const insets = { top: 10, right: 0, bottom: 0, left: 0 };
    // Said before there is a view, it is told on opening.
    view.place(place());
    view.attach(canvas());
    for (let i = 0; i < 3; i++) {
      view.place(place());
      view.setTextInsets({ ...insets });
    }
    expect(told.place.mock.calls).toEqual([[0, place()]]);
    expect(told.setTextInsets.mock.calls).toEqual([[insets]]);
    view.place(place(2));
    view.place(place(2));
    view.setTextInsets({ ...insets, top: 0 });
    expect(told.place.mock.calls).toEqual([[0, place()], [0, place(2)]]);
    expect(told.setTextInsets.mock.calls).toHaveLength(2);
    view.dispose();
  });

  it('a second canvas replaces the first and its view, once; the first one’s late cleanup does nothing', () => {
    const { clients, view } = picture();
    const one = view.attach(canvas());
    view.attach(canvas());
    expect(clients).toHaveLength(2);
    expect(clients[0].calls.filter((call) => call === 'close')).toHaveLength(1);
    one();
    expect(clients[1].closed).toBe(false);
  });

  it('a first picture told by the old view after it was replaced counts for nothing', () => {
    const { clients, view } = picture();
    view.attach(canvas());
    const old = clients[0];
    view.attach(canvas());
    old.draw();
    expect(view.current.pictured).toBe(false);
  });

  it('dispose closes the view and leaves nothing pending; nothing after it opens anything', () => {
    const { clock, clients, view } = picture();
    view.attach(canvas());
    clients[0].draw();
    view.dispose();
    expect(clients[0].closed).toBe(true);
    expect(clock.pending).toBe(0);
    view.attach(canvas());
    view.setVisible(false);
    expect(clients).toHaveLength(1);
  });

  it('a view that cannot open is told once and not tried again for that canvas', () => {
    const failures: unknown[] = [];
    const view = new CameraPicture('cam', { visible: true, open: () => { throw new Error('no worker'); }, failed: (error) => failures.push(error) });
    const c = canvas();
    view.attach(c);
    view.attach(c);
    expect(failures).toHaveLength(1);
    expect(view.readout().started).toBe(false);
  });

  it('pauses while not in use (recorded footage on screen), as when hidden, and asks again when back in use', () => {
    const { clock, clients, view } = picture();
    view.attach(canvas());
    clients[0].draw();
    view.setInUse(false);
    expect(clients[0].calls).toEqual(['pause 0']);
    expect(view.readout()).toMatchObject({ paused: true, inUse: false, timers: 0 });
    expect(view.current.arriving).toBe(true);
    // Hidden and shown again while not in use: still paused, nothing asked.
    view.setVisible(false);
    view.setVisible(true);
    expect(clients[0].calls).toEqual(['pause 0']);
    expect(clock.pending).toBe(0);
    view.setInUse(true);
    expect(clients[0].calls).toEqual(['pause 0', 'resume 0']);
    expect(view.readout()).toMatchObject({ paused: false, inUse: true, timers: 1 });
    // In use again but hidden: paused until shown.
    view.setInUse(false);
    view.setVisible(false);
    view.setInUse(true);
    expect(clients[0].calls).toEqual(['pause 0', 'resume 0', 'pause 0']);
    view.setVisible(true);
    expect(clients[0].calls.at(-1)).toBe('resume 0');
  });

  // Opened and paused in one go, it still took a socket and a picture, which a clip then waited behind (2026-12-27).
  it('opens nothing while a recording is what the camera was opened for, and does once it is in use', () => {
    const { clients, view } = picture();
    view.setInUse(false);
    const detach = view.attach(canvas());
    expect(clients).toHaveLength(0);
    view.setInUse(true);
    expect(clients).toHaveLength(1);
    detach();
    view.setInUse(false);
    view.setInUse(true);
    expect(clients).toHaveLength(1);
  });

  it('does not flip to stopped ("Waiting for pictures") while waiting for a keyframe on a live stream', () => {
    const { clock, clients, view } = picture();
    view.setHealth({
      main: { state: 'live', since_us: 0, last_picture_us: null, reconnects: 0, warnings: [], probe: { codec: 'hevc', width: 3840, height: 2160 } },
      sub: { state: 'disabled', since_us: 0, last_picture_us: null, reconnects: 0, warnings: ['no_sub'], probe: {} },
    } as unknown as StreamsHealth);
    view.attach(canvas());
    clients[0].current = { profile: 'main', waitingForKey: true, heldBy: null };
    clients[0].draw(1, 3840, 2160);
    // 16 seconds pass with the retained 4K picture held while waiting for the next keyframe: stays arriving.
    for (let i = 0; i < 16; i++) clock.advance(READ_EVERY_MS);
    expect(view.current).toMatchObject({ pictured: true, arriving: true, stream: '4K' });
    // Once no longer waiting for a keyframe, stopping still flips arriving to false after STOPPED_AFTER_MS.
    clients[0].current = { profile: 'main', waitingForKey: false, heldBy: null };
    clock.advance(STOPPED_AFTER_MS);
    expect(view.current).toMatchObject({ pictured: true, arriving: false });
  });
});

