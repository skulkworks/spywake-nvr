import type { TextSettings } from './text-overlay-format';
import type { HitGeometry } from './box-paint';
import type { BoxSettings } from './box-settings';
import type { PictureView } from './decoder';
import { SLOT_CHANNEL, type LastPicture, type MediaCensus, type SlotNotice, type ViewReport, type WorkerReply, type WorkerRequest } from './media-protocol';
import { setConnections } from './live-spread';
import type { DeviceSize } from './stream-choice';
import type { Profile } from './api';
import { testHook, testSwitch } from '../../test-hooks';

type Reply = ViewReport | Exclude<WorkerReply, { type: 'signed-out' | 'census' | 'media-link' | 'slots' | 'views' }>;
type Callback = (reply: Reply) => void;
type View = { reply: Callback; signedOut?: () => void };

class PageMedia {
  private readonly worker: Worker;
  private readonly views = new Map<number, View>();
  private issued = 0;
  private work = 0;
  census: MediaCensus = { lanes: [], decoders: 0 };
  /** Whether the worker has a media socket open, as it last reported. */
  linkOpen = false;
  /** The credential the worker's open media was admitted with, as it last reported; null when not known. */
  principal: string | null = null;
  /** Whether the worker waits for a media slot (too many windows), as it last reported. */
  waitingForSlot = false;
  private readonly visibility = () => this.send({ type: 'visibility', visible: !document.hidden });
  /** The window is going: a window waiting for a slot may take this one's. */
  private readonly left = () => { if (this.linkOpen) announceFreed(this.principal); };

  constructor(origin: string) {
    this.worker = new Worker(new URL('./media-worker.ts', import.meta.url), { type: 'module', name: 'Spywake media' });
    this.worker.onmessage = ({ data }: MessageEvent<WorkerReply>) => {
      const start = performance.now();
      if (data.type === 'views') for (const report of data.reports) this.views.get(report.id)?.reply(report);
      else if (data.type === 'signed-out') {
        const callbacks = new Set([...this.views.values()].map(({ signedOut }) => signedOut));
        for (const callback of callbacks) if (callback) queueMicrotask(callback);
        window.dispatchEvent(new Event('sw-media-signed-out'));
      } else if (data.type === 'census') this.census = data.census;
      else if (data.type === 'media-link') {
        this.principal = data.open ? data.principal : null;
        report(this, 'linkOpen', data.open);
      }
      else if (data.type === 'slots') report(this, 'waitingForSlot', data.waiting);
      else this.views.get(data.id)?.reply(data);
      this.work += performance.now() - start;
    };
    this.worker.onerror = () => {
      for (const [id, view] of this.views) view.reply({ type: 'error', id, detail: 'The media worker stopped.' });
    };
    this.send({ type: 'init', origin, connections: setConnections(() => localStorage) });
    if (__SW_TEST_HOOKS__ && typeof window !== 'undefined') {
      // For the browser specs: codecs the worker treats as unplayable, a share of pictures counted late, and streams
      // whose key pictures fail in the decoder, set before the page loads (`swTestRefuseCodecs`, `swTestLate`,
      // `swTestFailKeys`) or later through `swMediaTestLate`.
      const refuse = testSwitch('swTestRefuseCodecs'), late = testSwitch('swTestLate'), failKeys = testSwitch('swTestFailKeys');
      if (Array.isArray(refuse) || typeof late === 'number' || Array.isArray(failKeys)) {
        this.send({ type: 'test', refuse: Array.isArray(refuse) ? refuse.map(String) : undefined, late: typeof late === 'number' ? late : undefined,
          failKeys: Array.isArray(failKeys) ? failKeys.filter((profile): profile is Profile => profile === 'main' || profile === 'sub') : undefined });
      }
      testHook('swMediaTestLate', (share: number) => this.send({ type: 'test', late: share }));
    }
    if (still.length) this.send({ type: 'still', tracks: still });
    if (boxes) this.send({ type: 'boxes', settings: boxes });
    if (cameraText) this.send({ type: 'camera-text', settings: cameraText });
    document.addEventListener('visibilitychange', this.visibility);
    if (typeof window !== 'undefined') window.addEventListener?.('pagehide', this.left);
    this.visibility();
  }

  register(reply: Callback, signedOut?: () => void) {
    const id = ++this.issued;
    this.views.set(id, { reply, signedOut });
    return id;
  }

  send(request: WorkerRequest, transfers: Transferable[] = []) {
    const start = performance.now();
    this.worker.postMessage(request, transfers);
    this.work += performance.now() - start;
  }

  /**
   * `keep`: the canvas of a recorded still stays on screen without its lane (`ArchiveEngine.close`). `last`: given the last
   * picture a live view drew, unless the worker is stopped first.
   */
  close(id: number, keep = false, last?: (picture: LastPicture | null) => void) {
    if (last) {
      this.views.set(id, { reply: (reply) => {
        if (reply.type !== 'last-picture') return;
        this.views.delete(id);
        last(reply.picture);
      } });
    } else this.views.delete(id);
    this.send({ type: 'close', id, ...(keep && { keep }), ...(last && { last: true }) });
  }

  terminate() {
    document.removeEventListener('visibilitychange', this.visibility);
    if (typeof window !== 'undefined') window.removeEventListener?.('pagehide', this.left);
    this.views.clear();
    this.worker.terminate();
  }

  get pageWorkMs() { return this.work; }
}

let page: PageMedia | undefined;
/** The mirror's tracks and whether each is moving, kept for a worker started later. */
let still: [string, number | null][] = [];
/** The owner's box settings, kept for a worker started later; null: the defaults. */
let boxes: BoxSettings | null = null;
let cameraText: TextSettings | undefined;

export function sendCameraText(settings: TextSettings) {
  cameraText = settings;
  page?.send({ type: 'camera-text', settings });
}

/** Tell the media worker the owner's box settings: the whole set, when one changes. */
export function setBoxSettings(settings: BoxSettings) {
  boxes = settings;
  page?.send({ type: 'boxes', settings });
}

/** Give the media worker every track the mirror shows (track ID → `stationary_since_us`, null while moving), the whole set. */
export function setStillTracks(tracks: ReadonlyMap<string, number | null>) {
  still = [...tracks];
  page?.send({ type: 'still', tracks: still });
}

/** The person is where clips are picked: the media worker has a socket ready for one, for 20 s from the last time it is told. */
export function warmRecordings() { page?.send({ type: 'warm' }); }

export function pageMedia(origin: string) {
  if (location.origin !== origin || !origin.startsWith('https://')) throw new Error('The media worker requires the server’s HTTPS origin.');
  return page ??= new PageMedia(origin);
}
export function resetPageMedia() {
  const was = page;
  page?.terminate();
  page = undefined;
  cameraText = undefined;
  if (was?.linkOpen) tell('linkOpen');
  if (was?.waitingForSlot) tell('waitingForSlot');
  // Its worker's sockets are gone with it: a window waiting for a slot may take this one's.
  if (was?.linkOpen) announceFreed(was.principal);
}

/**
 * Tells the other windows of this browser that this one has let its media slot go, naming the credential it
 * was admitted with, as the waiting windows require; nothing when that is not known.
 */
function announceFreed(principal: string | null) {
  if (!principal || typeof BroadcastChannel !== 'function') return;
  const channel = new BroadcastChannel(SLOT_CHANNEL);
  channel.postMessage({ type: 'freed', principal } satisfies SlotNotice);
  channel.close();
}

const watchers = { linkOpen: new Set<() => void>(), waitingForSlot: new Set<() => void>() };
type Watched = keyof typeof watchers;
function tell(what: Watched) { for (const listener of [...watchers[what]]) listener(); }
function report(media: PageMedia, what: Watched, value: boolean) {
  if (media[what] === value) return;
  media[what] = value;
  if (media === page) tell(what);
}
function watch(what: Watched, listener: () => void): () => void {
  watchers[what].add(listener);
  return () => { watchers[what].delete(listener); };
}

/**
 * Whether this window waits for a media slot: its credential already streams in as many windows as the server allows
 * ("Too many windows"), within 100 ms of a change; false with no worker.
 */
export function mediaWaitingForSlot(): boolean { return page?.waitingForSlot ?? false; }
/** Calls `listener` each time this window starts or stops waiting for a media slot. Returns the unsubscribe function. */
export const watchSlotWait = (listener: () => void) => watch('waitingForSlot', listener);
/** Whether the page's media worker has a media socket open (within 100 ms of a change); false with no worker. */
export function mediaLinkOpen(): boolean { return page?.linkOpen ?? false; }
/**
 * Calls `listener` each time the page's media socket opens or closes (the outage banner follows
 * it). Returns the unsubscribe function.
 */
export const watchMediaLink = (listener: () => void) => watch('linkOpen', listener);
/**
 * What the page's media worker holds open, as it last reported (it reports within 100 ms of a change), or null when
 * the page has no media worker. For tests and diagnostics.
 */
export function mediaCensus(): MediaCensus | null { return page ? page.census : null; }

export function displayedSize(canvas: HTMLCanvasElement): DeviceSize {
  const { width, height } = canvas.getBoundingClientRect();
  if (width <= 0 || height <= 0) return { width: 0, height: 0 };
  const scale = window.devicePixelRatio || 1;
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)), ratio: scale, css: { width, height } };
}

/** What a press on `canvas` is made against: its size on the page and the part of the picture it was last told to show. */
export function hitGeometry(canvas: HTMLCanvasElement, view: PictureView | null = null): HitGeometry | null {
  const { css } = displayedSize(canvas);
  return css ? { ...css, view } : null;
}

export function observeDisplayedSize(canvases: readonly HTMLCanvasElement[], report: (index: number, size: DeviceSize) => void) {
  const reportAll = () => canvases.forEach((canvas, index) => report(index, displayedSize(canvas)));
  let resolution: MediaQueryList;
  const ratioChanged = () => { watchRatio(); reportAll(); };
  const watchRatio = () => {
    resolution?.removeEventListener('change', ratioChanged);
    resolution = window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`);
    resolution.addEventListener('change', ratioChanged);
  };
  const observer = new ResizeObserver((entries) => {
    for (const entry of entries) {
      const index = canvases.indexOf(entry.target as HTMLCanvasElement);
      if (index >= 0) report(index, displayedSize(canvases[index]));
    }
  });
  for (const canvas of canvases) observer.observe(canvas);
  window.addEventListener('resize', reportAll);
  watchRatio();
  return () => {
    observer.disconnect();
    window.removeEventListener('resize', reportAll);
    resolution.removeEventListener('change', ratioChanged);
  };
}

export function offscreen(canvas: HTMLCanvasElement, size: DeviceSize) {
  if (!canvas.transferControlToOffscreen) throw new Error('This browser cannot transfer a canvas to the media worker.');
  const output = canvas.transferControlToOffscreen();
  output.width = size.width;
  output.height = size.height;
  return output;
}
