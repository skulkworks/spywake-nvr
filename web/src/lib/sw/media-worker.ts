import { ArchiveEngine } from './archive-engine';
import { Control } from './control';
import { availableCodecs, decodersAlive } from './decoder';
import { LiveEngine, setTestFailKeys, setTestLate, watchLine } from './live-engine';
import { MediaSession } from './media';
import { LINE } from './stream-choice';
import type { ViewReport, WorkerReply, WorkerRequest } from './media-protocol';
import { HIT_UNANSWERED } from './box-paint';
import { onTextFont } from './text-font';
import { setTextSettings } from './text-overlay-format';
import { setBoxSettings } from './box-settings';
import { setStillTracks, setTrackClasses } from './overlays';
import { PAINT_LOG } from './paint-log';
import type { SoundFault } from './sound-feed';

type Engine = LiveEngine | ArchiveEngine;
const views = new Map<number, Engine>();
const pending = new Map<number, WorkerRequest[]>();
let session: MediaSession;
let visible = true;
let codecs: ReturnType<typeof availableCodecs> | undefined;

function send(message: WorkerReply, transfer: Transferable[] = []) { postMessage(message, { transfer }); }

// The pictures on screen again, also a paused one, once the letters of their text have come.
onTextFont(() => { for (const engine of views.values()) engine.boxesChanged(); });

function updateGridDelays() {
  const live = liveEngines();
  const count = live.reduce((sum, view) => sum + view.visibleViewCount, 0);
  for (const view of live) view.setPageViewCount(count);
}

async function handle(message: WorkerRequest) {
  if (message.type === 'init') {
    session = new MediaSession(new Control(message.origin), () => send({ type: 'signed-out' }), message.connections);
    return;
  }
  if (message.type === 'visibility') {
    visible = message.visible;
    if (visible) {
      session?.line.back(wall(), false);
      startCounting();
    }
    for (const engine of views.values()) engine.setVisible(visible);
    updateGridDelays();
    return;
  }
  if (message.type === 'warm') {
    if (visible) session.warm();
    return;
  }
  if (message.type === 'still') {
    setStillTracks(message.tracks);
    return;
  }
  if (message.type === 'test') {
    if (!__SW_TEST_HOOKS__) return;
    const refuse = message.refuse;
    if (refuse) codecs = (codecs ?? availableCodecs()).then((found) => found.filter((codec) => !refuse.includes(codec)));
    if (message.late !== undefined) setTestLate(message.late);
    if (message.failKeys) setTestFailKeys(message.failKeys);
    return;
  }
  if (message.type === 'camera-text') {
    setTextSettings(message.settings);
    for (const engine of views.values()) engine.boxesChanged();
    return;
  }
  if (message.type === 'boxes') {
    setBoxSettings(message.settings);
    for (const engine of views.values()) engine.boxesChanged();
    return;
  }
  if (message.type === 'close') {
    const engine = views.get(message.id);
    if (message.last) {
      const picture = engine instanceof LiveEngine ? engine.lastPicture(0) : null;
      send({ type: 'last-picture', id: message.id, picture }, picture ? [picture.bitmap] : []);
    }
    if (engine instanceof ArchiveEngine) engine.close(message.keep);
    else engine?.close();
    views.delete(message.id);
    pending.delete(message.id);
    updateGridDelays();
    return;
  }
  if (message.type === 'live' || message.type === 'archive') {
    setTrackClasses(message.info.classes);
    const commands: WorkerRequest[] = [];
    pending.set(message.id, commands);
    const supported = await (codecs ??= availableCodecs());
    if (pending.get(message.id) !== commands) return;
    pending.delete(message.id);
    if (!supported.length) throw new Error('The media worker could not open H.264 or H.265 through WebCodecs.');
    if (typeof requestAnimationFrame !== 'function') throw new Error('The media worker has no animation frame clock.');
    if (message.type === 'live') session.line.back(wall(), false);
    const engine = message.type === 'live'
      ? new LiveEngine(message.info, supported, message.targets, message.started - performance.timeOrigin, session, visible)
      : new ArchiveEngine(message.info, message.camera, message.profile, message.range,
        supported, message.canvas, message.fps, message.coverage, session, visible, message.follow, message.scrubCard, message.place, message.tile);
    views.set(message.id, engine);
    updateGridDelays();
    for (const command of commands) await handle(command);
    return;
  }

  const queue = pending.get(message.id);
  if (queue) { queue.push(message); return; }
  const engine = views.get(message.id);
  if (message.type === 'text-insets') {
    engine?.setTextInsets(message.insets);
    return;
  }
  if (message.type === 'snapshot') {
    // Answered when the picture is in, without holding up the commands after it.
    const boxes = message.boxes === true;
    const taking = engine instanceof LiveEngine ? engine.snapshot(message.index, boxes, message.text, message.part)
      : engine instanceof ArchiveEngine ? engine.snapshot(boxes, message.text, message.part) : Promise.resolve(null);
    void taking.then((value) => send({ type: 'snapshot', id: message.id, request: message.request, value }));
    return;
  }
  if (message.type === 'held') {
    const taking = engine instanceof LiveEngine ? engine.held(message.index, message.part, message.most) : Promise.resolve(null);
    void taking.then((value) => send({ type: 'held', id: message.id, request: message.request, value }));
    return;
  }
  if (message.type === 'hide-boxes') {
    engine?.hideBoxes(message.hidden);
    return;
  }
  if (message.type === 'let-go') {
    if (engine instanceof LiveEngine) engine.letGo(message.index);
    return;
  }
  if (message.type === 'hit') {
    const value = engine instanceof LiveEngine ? engine.hit(message.index, message.x, message.y, message.touch, message.against, message.at)
      : engine instanceof ArchiveEngine ? engine.hit(message.x, message.y, message.touch, message.against, message.at) : HIT_UNANSWERED;
    send({ type: 'hit', id: message.id, request: message.request, value });
    return;
  }
  if (__SW_TEST_HOOKS__ && message.type === 'probe') {
    const value = engine instanceof LiveEngine ? engine.probe(message.index) : engine instanceof ArchiveEngine ? engine.probe() : null;
    send({ type: 'probe', id: message.id, request: message.request, value });
    return;
  }
  if (message.type === 'sound') {
    const { id, index, port, baseUs } = message;
    const fault = (why: SoundFault | { code: string }) => send({ type: 'sound-fault', id, index, fault: why });
    if (engine instanceof LiveEngine) engine.hear(index, port, baseUs, fault);
    else engine?.hear(port, baseUs, fault);
    return;
  }
  if (engine instanceof LiveEngine) {
    if (message.type === 'place') {
      // Every step of a zoom comes this way: the delays only follow a view laid out by it.
      const count = engine.visibleViewCount;
      engine.place(message.index, message.place, message.framing);
      if (engine.visibleViewCount !== count) updateGridDelays();
    }
    else if (message.type === 'focus') engine.setFocus(message.index, message.focus);
    else if (message.type === 'event-tracks') engine.setEventTracks(message.index, message.tracks);
    else if (message.type === 'event-regions') engine.setEventRegions(message.index, message.regions);
    else if (__SW_TEST_HOOKS__ && message.type === 'measure') send({ type: 'measurement', id: message.id, request: message.request, value: engine.measure() });
    else if (message.type === 'resize') {
      engine.resize(message.index, message.size);
      updateGridDelays();
    }
    else if (message.type === 'profile') engine.select(message.index, message.profile);
    else if (message.type === 'retry') engine.restart(message.index);
    else if (message.type === 'try-main') engine.tryMain(message.index);
    else if (message.type === 'health') engine.updateHealth(message.index, message.health);
    else if (message.type === 'activity') {
      if (message.active) engine.resume(message.index);
      else engine.pause(message.index);
      updateGridDelays();
    }
  } else if (engine instanceof ArchiveEngine) {
    switch (message.type) {
      case 'resize': engine.resize(message.size); break;
      case 'play': engine.play(message.rate, message.at, message.sequence); break;
      case 'pause': engine.pause(); break;
      case 'hold': engine.shortPause(); break;
      case 'stop-at': engine.stopAt = message.at; break;
      case 'step': engine.step(message.direction); break;
      case 'seek': engine.seek(message.at, message.rate); break;
      case 'scrub': engine.scrub(message.at); break;
      case 'place': engine.place(message.place, message.serial ?? 0); break;
      case 'put-away': engine.putAway(); break;
      case 'focus': engine.setFocus(message.focus); break;
      case 'event-tracks': engine.setEventTracks(message.tracks); break;
      case 'event-regions': engine.setEventRegions(message.regions); break;
    }
  }
}

self.onmessage = ({ data }: MessageEvent<WorkerRequest>) => {
  void handle(data).catch((error: unknown) => {
    if ('id' in data) send({ type: 'error', id: data.id, detail: error instanceof Error ? error.message : 'Media worker failed.' });
  });
};

const liveEngines = () => [...views.values()].filter((view) => view instanceof LiveEngine);
/** In seconds. It goes on while the computer sleeps. */
const wall = () => Date.now() / 1000;
let lineAt = wall();
/** How often the worker got round to its timer since then: with pictures waiting to be taken in, it hardly does. */
let turns = 0;
function startCounting() {
  lineAt = wall();
  turns = 0;
}
function lineChanged() {
  for (const engine of liveEngines()) engine.lineChanged();
  session.live.respread();
}
// Another network, or the same one after a break: main is tried at once.
self.addEventListener('online', () => {
  if (!session) return;
  session.line.reset();
  lineChanged();
});

const TURN_MS = 100;
let census = '';
let linkOpen = false;
let linkPrincipal: string | null = null;
let waitingForSlot = false;
setInterval(() => {
  const now = wall(), live = liveEngines(), playing = visible && live.length > 0 && session?.linkOpen();
  turns++;
  if (session?.line.back(now, playing)) lineChanged();
  if (playing && Math.abs(now - lineAt) >= LINE.sample) {
    const seconds = now - lineAt;
    if (watchLine(session.line, live, now, seconds, turns * TURN_MS / 1000 < seconds * 0.3, session.live.isSpread)) session.live.respread();
    startCounting();
  }
  // Whether this window waits for a media slot (too many windows), when it changes.
  const waiting = session?.waitingForSlot ?? false;
  if (waiting !== waitingForSlot) {
    waitingForSlot = waiting;
    send({ type: 'slots', waiting });
  }
  // Whether a media socket is open, for the page's "Can't reach the server", when it changes.
  // With the credential the window was admitted with, once known, which the page names when it closes.
  const open = session?.linkOpen() ?? false;
  const principal = open ? session?.admittedPrincipal() ?? null : null;
  if (open !== linkOpen || principal !== linkPrincipal) {
    linkOpen = open;
    linkPrincipal = principal;
    send({ type: 'media-link', open, principal });
  }
  // For tests (`swMediaCensus`), only in the test build: the census goes to the page only when it changes, so an idle
  // page hears nothing.
  if (__SW_TEST_HOOKS__) {
    const now = { lanes: session?.census() ?? [], decoders: decodersAlive() };
    const key = JSON.stringify(now);
    if (key !== census) {
      census = key;
      send({ type: 'census', census: now });
    }
  }
  const reports: ViewReport[] = [];
  for (const [id, engine] of views) {
    if (engine instanceof LiveEngine) reports.push({ type: 'live', id, stats: engine.stats() });
    // In the test build each status carries the paints made since the one before (`swRecordedPaints`).
    else if (__SW_TEST_HOOKS__) {
      const { paints, dropped } = PAINT_LOG.takePaints(engine);
      reports.push({ type: 'archive', id, status: { ...engine.status, paints, paintsDropped: dropped } });
    } else reports.push({ type: 'archive', id, status: engine.status });
  }
  if (reports.length) send({ type: 'views', reports });
}, TURN_MS);
