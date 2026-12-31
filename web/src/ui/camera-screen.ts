// What the camera screen rests on, as plain functions: where the whole picture goes in the picture area, what the
// stream chip says, where back goes, which camera a number key opens, and what the screen says in each state.
// Health words come from the grid's model (`tile-state.ts`); the number keys use the grid's arrangement and rule.
import type { Health } from '../lib/sw/api';
import { sameView, type PictureView, type TilePlace } from '../lib/sw/decoder';
import type { DeviceSize } from '../lib/sw/stream-choice';
import { ASPECT, type SavedLayout } from './grid';
import { cameraForListKey, cameraLists } from './camera-list';
import type { CatalogCamera } from './cameras';
import { arrange } from './grid-screen';
import { drawnSize, shownPart, type PictureBox } from './tile-picture';
import { fullStateWords, streamFor, tileState, type Tone } from './tile-state';

/** The whole picture's box in the picture area, in CSS pixels from its top left, and the same size in device pixels. */
export type FittedPicture = {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
  /** The drawn size in whole device pixels: what the picture's stream is chosen by. */
  readonly device: DeviceSize;
};

const NOTHING: FittedPicture = { left: 0, top: 0, width: 0, height: 0, device: { width: 0, height: 0 } };

/**
 * The picture in an area of `w × h` CSS pixels, centred and never stretched. `cover` 0 (the default) is Whole: all of
 * it, with black where it doesn't reach. 1 is Fill: it covers the area whatever that cuts off, so its box reaches
 * outside the area, and the canvas holds only what the area shows of it (`pictureInArea`). Between them its size lies
 * between the two, for the move from one to the other. Worked out in device pixels, so the box starts and ends on whole
 * device pixels (the area itself starts on one) and a backing store measured from it is exactly the size drawn. The
 * picture keeps its proportions to within one device pixel's rounding.
 */
export function fitPicture(w: number, h: number, aspect: number, devicePixelRatio: number, cover = 0): FittedPicture {
  // A size, proportion or device pixel ratio that is not a finite number fits nothing.
  if (![w, h, aspect, devicePixelRatio].every(Number.isFinite)) return NOTHING;
  const scale = devicePixelRatio > 0 ? devicePixelRatio : 1;
  // A hair of tolerance, so 390 × 3 measured as 1169.9999 is still 1170.
  const W = Math.floor(w * scale + 1e-6);
  const H = Math.floor(h * scale + 1e-6);
  if (!(W > 0) || !(H > 0) || !(aspect > 0)) return NOTHING;
  const whole = Math.min(W / aspect, H), exact = whole + (Math.max(W / aspect, H) - whole) * cover;
  const width = Math.max(1, Math.round(exact * aspect)), height = Math.max(1, Math.round(exact));
  const left = Math.floor((W - width) / 2);
  const top = Math.floor((H - height) / 2);
  return { left: left / scale, top: top / scale, width: width / scale, height: height / scale, device: { width, height } };
}

/**
 * What an area of `w × h` CSS pixels shows of a picture fitted in it: where the canvas goes, and the part of the
 * picture it holds (null for all of it). The canvas is never larger than the area, however much of the picture Fill
 * cuts off: a tall camera covering a wide window would otherwise need a canvas several times the window's size, which
 * Safari gives up on. On whole device pixels, as the picture's box is. Zoomed in (`level`), a picture shown whole grows
 * into the room beside it until the canvas fills the area, and the part goes past the box as far (below 0, above 1).
 */
export function pictureInArea(at1: FittedPicture, w: number, h: number, devicePixelRatio: number, level = 1): { canvas: PictureBox; part: PictureView | null } {
  const scale = devicePixelRatio > 0 ? devicePixelRatio : 1;
  const width = Math.floor(w * scale + 1e-6) / scale, height = Math.floor(h * scale + 1e-6) / scale;
  const zoomed = level > 1 && at1.width > 0 && at1.height > 0;
  const grown = (start: number, length: number, room: number) => {
    if (!zoomed || length >= room) return { start, length };
    const size = Math.min(room, Math.round(length * level * scale) / scale);
    return { start: Math.floor((room - size) / 2 * scale + 1e-6) / scale, length: size };
  };
  const across = grown(at1.left, at1.width, width), down = grown(at1.top, at1.height, height);
  const box = { left: across.start, top: down.start, width: across.length, height: down.length };
  if (zoomed && (box.width > at1.width || box.height > at1.height)) {
    const canvas = { left: Math.max(0, box.left), top: Math.max(0, box.top), width: Math.min(width, box.width), height: Math.min(height, box.height) };
    return {
      canvas,
      part: { x: (canvas.left - at1.left) / at1.width, y: (canvas.top - at1.top) / at1.height, w: canvas.width / at1.width, h: canvas.height / at1.height },
    };
  }
  const part = shownPart(box, width, height);
  if (!part) return { canvas: { left: box.left, top: box.top, width: box.width, height: box.height }, part: null };
  const left = Math.max(0, box.left), top = Math.max(0, box.top);
  return {
    canvas: { left, top, width: Math.min(width, box.left + box.width) - left, height: Math.min(height, box.top + box.height) - top },
    part,
  };
}

/** The area as fractions of the picture's box (`PicturePart`), in whole device pixels as the box is. */
export function areaPart(box: FittedPicture, w: number, h: number, devicePixelRatio: number): { w: number; h: number } | undefined {
  if (!(box.width > 0) || !(box.height > 0)) return undefined;
  const scale = devicePixelRatio > 0 ? devicePixelRatio : 1;
  return { w: Math.floor(w * scale + 1e-6) / scale / box.width, h: Math.floor(h * scale + 1e-6) / scale / box.height };
}

/**
 * What the canvas holds (`TilePlace`) where `pictureInArea` puts it: `view` is the part of the picture drawn (the zoom
 * within what Fill leaves in view) and `picture` the whole picture's size in device pixels, which its stream is chosen by.
 * What Fill cuts off is marked at the edges; zoomed in nothing is, as what is out of view is then the zoom's doing.
 */
export function placeInArea({ canvas: { width, height }, part }: ReturnType<typeof pictureInArea>, view: PictureView | null, picture: DeviceSize, devicePixelRatio: number): TilePlace {
  const ratio = devicePixelRatio > 0 ? devicePixelRatio : 1;
  return { size: { ...drawnSize({ width, height }, ratio), ratio, css: { width, height } }, view, picture, marks: part !== null && sameView(view, part) };
}

/** The main stream's proportions as the server probed them, or undefined until it has. */
export function mainAspect(health: Pick<Health, 'streams'> | undefined): number | undefined {
  const probe = health?.streams.main.probe;
  return probe?.width && probe.height && probe.width > 0 && probe.height > 0 ? probe.width / probe.height : undefined;
}

/**
 * The picture's proportions: the main stream's as the server probed them (a sub stream is sometimes squeezed and
 * is drawn to the main's), else those of the picture on screen, else 16:9.
 */
export function screenAspect(health: Pick<Health, 'streams'> | undefined, shown: { width: number; height: number } | null): number {
  const main = mainAspect(health);
  if (main) return main;
  if (shown && shown.width > 0 && shown.height > 0) return shown.width / shown.height;
  return ASPECT;
}

/**
 * The stream chip's words for a picture of `width × height` as the view reports it, or null before there is one.
 * By the picture's size, whichever way the camera is turned: 4K from 3840 on the long side or 2160 on the short;
 * HD from 1280 on the long side or 720 on the short; SD below that.
 */
export function streamLabel(width: number, height: number): '4K' | 'HD' | 'SD' | null {
  if (!(width > 0) || !(height > 0)) return null;
  const long = Math.max(width, height), short = Math.min(width, height);
  if (long >= 3840 || short >= 2160) return '4K';
  if (long >= 1280 || short >= 720) return 'HD';
  return 'SD';
}

/**
 * Where back (the overlay's control, Esc) goes from the camera screen: one step back in history when the page
 * before this one is this app's grid or its events browser (the list as it was, the same as the browser's Back);
 * otherwise (opened by a link or a typed address, or after another of the app's pages) the grid, replacing the
 * address, so back never leaves the app.
 */
export function backAction(previous: string | null): 'history-back' | 'replace-grid' {
  return previous === 'grid' || previous === 'events' ? 'history-back' : 'replace-grid';
}

/** What the button of the timeline or of the camera's events does now: "Show timeline", "Hide events". */
export const toggleName = (what: 'timeline' | 'events', on: boolean): string => `${on ? 'Hide' : 'Show'} ${what}`;

/** What the back control says and links to: Events when the camera was opened from the events browser, else the grid. */
export function backTarget(previous: string | null): { label: string; href: string } {
  return previous === 'events' ? { label: 'Back to Events', href: '/events' } : { label: 'Back to the grid', href: '/' };
}

/** What the screen knows of a key press, for `keyAction`. */
export type KeyInput = {
  readonly key: string;
  /** The key is held down and this press is the browser repeating it. */
  readonly repeat: boolean;
  readonly signedIn: boolean;
  /** Focus is inside a dialog (the sheet, or any other): the key is the dialog's. */
  readonly inDialog: boolean;
  /** The grid's own rule allows the key (`gridKeyAllowed`: not while typing, no modifier). */
  readonly allowed: boolean;
  /** The timeline is up (or coming up): Esc takes it down before it goes back. */
  readonly panelUp?: boolean;
  /** The events are up in a column of their own (or coming up): Esc takes them down after the timeline, before it goes back. */
  readonly eventsUp?: boolean;
  /** Focus is on a button or a link: Space is its own (it presses it). */
  readonly onControl?: boolean;
  /** Focus is on a range slider (the zoom slider): its own arrow keys win over the events list. */
  readonly onSlider?: boolean;
  /** The camera's events list is on screen: its own column, or the list under the dock. */
  readonly hasList?: boolean;
  /** A zoom selection is being dragged over the picture: Esc cancels it first. */
  readonly selecting?: boolean;
  /** An enhanced picture is shown or being made, and no outline is being dragged over it: Esc brings the recorded one back. */
  readonly enhanced?: boolean;
  /** An area is searched, or about to be drawn: Esc ends that before it closes anything. */
  readonly areaOn?: boolean;
  /** The talk bar is open: Esc shuts it first. */
  readonly talkOpen?: boolean;
  /** The picture is zoomed: Esc resets it before it takes the timeline down. */
  readonly zoomed?: boolean;
  /** ⌘ on a Mac, Ctrl elsewhere, is held with no other modifier (`zoomHandHeld`): with ↑ or ↓ it zooms the picture. */
  readonly zoomHand?: boolean;
  /** Focus is in a text field (an input, a text area, a select, editable text). */
  readonly typing?: boolean;
};

/**
 * ⌘ on a Mac (Ctrl elsewhere) held alone, for the picture's zoom keys: not with Shift, Alt or the other of ⌘ and
 * Ctrl, not while composing text, and not once something else has taken the key.
 */
export function zoomHandHeld(
  event: { readonly metaKey: boolean; readonly ctrlKey: boolean; readonly altKey: boolean; readonly shiftKey: boolean; readonly isComposing?: boolean; readonly defaultPrevented?: boolean },
  apple: boolean,
): boolean {
  if (event.altKey || event.shiftKey || event.isComposing || event.defaultPrevented) return false;
  return apple ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
}

/**
 * What a key press does on the camera screen. Nothing while signed out, while held down after its first press, or
 * with focus in a dialog: not even bringing the overlay back. Otherwise it brings the overlay back (`activity`), and
 * under the grid's rule T brings the timeline up or takes it down (`panel`), V does the same for the events (`events`),
 * Esc does one step per press:
 * cancels a zoom selection being dragged (`cancel-selection`), else ends Enhance (`end-enhance`), else ends an area search (`end-area-search`), else shuts the talk bar (`close-talk`; H talks while it is open, `talk`), else closes an open menu of the dock (the screen hands
 * the dock every key first while one is open, and the press that starts a selection closes it), else resets the
 * picture's zoom (`reset-zoom`), else takes the timeline down when it is up (`close-panel`), else the events
 * (`close-events`), else goes back; a digit may open
 * another camera (`number`), Space plays or pauses (`play`; not with focus on a button or link, which Space presses),
 * `,` and `.` step one picture back or forward (`step-backward`, `step-forward`; the screen acts on them only
 * while recorded footage is paused), and `ArrowDown` and `ArrowUp` walk the camera's events list (`event-older`,
 * `event-newer`; only while the list is shown and focus is not on the zoom slider). With ⌘ (Ctrl off a Mac) held
 * alone, `ArrowUp` and `ArrowDown` zoom the picture in and out (`zoom-in`, `zoom-out`), repeating while
 * held; not while typing, on the zoom slider or in a dialog, where they are what they were. C opens the camera
 * switcher's list (`cameras`); inside it, a dialog, every key is the list's. B turns boxes on or off (`boxes`, with analysis:
 * the screen acts on it only where the camera has detection). F puts the page in full screen or takes it out
 * (`full-screen`). W changes how the picture fits its space (`fit`): Fill or the whole picture. I shows or hides the
 * performance figures (`performance`). O switches between an enhanced picture and the original (`compare`), while there is one.
 */
export type KeyAction =
  | 'none' | 'activity' | 'back' | 'number' | 'panel' | 'close-panel' | 'events' | 'close-events' | 'cancel-selection' | 'reset-zoom'
  | 'play' | 'step-backward' | 'step-forward' | 'event-older' | 'event-newer' | 'zoom-in' | 'zoom-out' | 'cameras' | 'boxes'
  | 'full-screen' | 'fit' | 'performance' | 'sound' | 'talk' | 'close-talk' | 'end-enhance' | 'compare' | 'end-area-search';
export function keyAction(input: KeyInput): KeyAction {
  if (!input.signedIn || input.inDialog) return 'none';
  if (input.zoomHand && !input.typing && !input.onSlider && (input.key === 'ArrowUp' || input.key === 'ArrowDown')) {
    return input.key === 'ArrowUp' ? 'zoom-in' : 'zoom-out';
  }
  if (input.repeat) return 'none';
  if (!input.allowed) return 'activity';
  if (input.key === 'Escape') {
    if (input.selecting) return 'cancel-selection';
    if (input.enhanced) return 'end-enhance';
    if (input.areaOn) return 'end-area-search';
    if (input.talkOpen) return 'close-talk';
    if (input.zoomed) return 'reset-zoom';
    if (input.panelUp) return 'close-panel';
    return input.eventsUp ? 'close-events' : 'back';
  }
  if (input.key === 't' || input.key === 'T') return 'panel';
  if (input.key === 'v' || input.key === 'V') return 'events';
  if (input.key === 'i' || input.key === 'I') return 'performance';
  if (input.key === 'm' || input.key === 'M') return 'sound';
  if (input.key === 'h' || input.key === 'H') return input.talkOpen ? 'talk' : 'activity';
  if (input.key === 'c' || input.key === 'C') return 'cameras';
  if (input.key === 'b' || input.key === 'B') return 'boxes';
  if (input.key === 'f' || input.key === 'F') return 'full-screen';
  if (input.key === 'w' || input.key === 'W') return 'fit';
  if (input.key === 'o' || input.key === 'O') return 'compare';
  if (input.key === ' ') return input.onControl ? 'activity' : 'play';
  if (input.key === ',') return 'step-backward';
  if (input.key === '.') return 'step-forward';
  if (input.key === 'ArrowDown') return input.hasList && !input.onSlider ? 'event-older' : 'activity';
  if (input.key === 'ArrowUp') return input.hasList && !input.onSlider ? 'event-newer' : 'activity';
  // 0 is the timeline's 1 h while it is up (the transport's), whatever has the focus: never camera 10 then.
  if (input.key === '0' && input.panelUp) return 'activity';
  return /^[0-9]$/.test(input.key) ? 'number' : 'activity';
}

/**
 * Runs `leave` the first time it is called and never again: the screen leaves at most once, however fast or often
 * Esc or the Back control asks (history moves after the call returns, so a second back would step past the grid).
 */
export function leaveOnce(leave: () => void): () => void {
  let left = false;
  return () => {
    if (left) return;
    left = true;
    leave();
  };
}

/** Space the grid area pads itself with on each side (`--sw-grid-gap`), so the camera screen sees the grid's width. */
export const GRID_AREA_PADDING = 2;

/**
 * The grid's order of its cameras (the Active ones), for everything on the camera screen that goes by it, through the
 * camera list (`cameraLists`): the number keys, the camera switcher's list and the swipes to the previous or next camera.
 * When the grid has been drawn in this page load (`drawn`) with the same cameras, the order it was last drawn in:
 * exactly what the person saw. Otherwise (a camera opened by its address, or the cameras changed since) the order the
 * grid would draw in this window (`arrange`, with the saved layout). That computed order can differ from the grid's by
 * a column near a width boundary, since the window less the grid's padding is not quite the grid's own box
 * (safe-area insets, a scrollbar).
 */
export function gridOrder(
  cameras: readonly Pick<CatalogCamera, 'id' | 'state'>[], saved: SavedLayout | null,
  windowWidth: number, windowHeight: number, drawn: readonly string[] | null = null,
): string[] {
  const ids = cameras.filter((camera) => camera.state === 'active').map((camera) => camera.id);
  const known = new Set(ids);
  if (drawn !== null && drawn.length === ids.length && drawn.every((id) => known.has(id))) return [...drawn];
  const width = Math.max(1, windowWidth - 2 * GRID_AREA_PADDING);
  const height = Math.max(1, windowHeight - 2 * GRID_AREA_PADDING);
  return arrange(ids, saved, width, height).tiles.map((tile) => tile.id);
}

/**
 * The camera a number key opens from the camera screen: one of the grid's first ten cameras in the camera list
 * (`cameraLists` over `gridOrder`, so never a Hidden camera). Null for any other key, a key past the grid's last
 * camera, or the camera already on screen.
 */
export function cameraForNumberKey(
  key: string, cameras: readonly CatalogCamera[], saved: SavedLayout | null,
  windowWidth: number, windowHeight: number, current: string, drawn: readonly string[] | null = null,
): string | null {
  const lists = cameraLists(cameras, gridOrder(cameras, saved, windowWidth, windowHeight, drawn));
  const id = cameraForListKey(key, lists);
  return id === current ? null : id;
}

export type ScreenInput = {
  /** The session is signed in; signed out, the screen waits quietly behind the sheet. */
  readonly signedIn: boolean;
  /** The catalog has arrived (null while it is still loading). */
  readonly catalogLoaded: boolean;
  /** The camera's catalog entry; undefined when it is not in the catalog. */
  readonly camera: { readonly name: string; readonly enabled: boolean } | undefined;
  readonly health: Health | undefined;
  /** Now, in milliseconds since the epoch. */
  readonly now: number;
  readonly timeZone: string;
  /** The server's clock minus this device's, in milliseconds, for health times. 0 if absent. */
  readonly offsetMs?: number;
  /** The view has drawn its first picture: there is a picture on the canvas. */
  readonly pictured: boolean;
  /** Pictures are arriving now (the view's counter rose lately). */
  readonly arriving: boolean;
  /** When the view last drew a picture (milliseconds since the epoch): the age an offline camera's words give. */
  readonly drawnAt?: number | null;
  /** Neither of the camera's streams plays in this browser: its words (`unplayableWords`), or null. */
  readonly unplayable?: { readonly chip: string; readonly headline: string; readonly detail: string } | null;
  /** This window waits for a media slot (too many windows): no picture comes until one frees. */
  readonly waitingForSlot?: boolean;
};

export type ScreenState = {
  /**
   * signed-out: behind the sheet, the camera's name and nothing else, as the grid's tiles show then;
   * loading: the catalog is not here yet; missing: no such camera on this server; live: pictures arriving;
   * opening: before the first picture with nothing against it; stopped: pictures stopped with the server's health
   * still saying live; health: what the server's health says of a camera that is not live; unplayable: neither of
   * its streams plays in this browser, so no picture is coming.
   */
  readonly kind: 'signed-out' | 'loading' | 'missing' | 'live' | 'opening' | 'stopped' | 'health' | 'unplayable';
  readonly tone: Tone;
  readonly pulse: boolean;
  /** The overlay's state chip: "Live", or the state in a word or two; empty for none. */
  readonly chip: string;
  /** Over the picture, large; null while live. */
  readonly headline: string | null;
  /** Under the headline, quieter. */
  readonly detail: string | null;
  /** A third line, quieter still ("The last picture is shown dimmed."). */
  readonly note: string | null;
  /** The last picture stays on screen, dimmed, under the words. */
  readonly dimmed: boolean;
  /** When the words next change with no new health, or null. */
  readonly changesAt: number | null;
  /**
   * A view may be opened for this camera now: it is in the catalog, turned on, and its health (if any
   * yet) says a stream is live. A camera turned off, offline, failing, stalled or still connecting is not asked for a
   * stream; once a view is open, the screen keeps it whatever the health says next.
   */
  readonly wantsStream: boolean;
};

const DIMMED_NOTE = 'The last picture is shown dimmed.';

/** What the camera screen says, from the catalog, health and the view's own state. */
export function screenState(input: ScreenInput): ScreenState {
  const { signedIn, catalogLoaded, camera, health, now, timeZone, offsetMs, pictured, arriving, drawnAt = null, unplayable = null, waitingForSlot = false } = input;
  const base = { note: null, dimmed: false, changesAt: null, wantsStream: false } as const;
  const missing = catalogLoaded && !camera;
  if (!signedIn && !missing) {
    // Behind the signed-out sheet: health is gone with the session, so nothing is known and nothing pulses.
    return { ...base, kind: 'signed-out', tone: 'off', pulse: false, chip: '', headline: camera?.name ?? null, detail: null };
  }
  if (!catalogLoaded) {
    return { ...base, kind: 'loading', tone: 'slow', pulse: true, chip: 'Connecting', headline: null, detail: 'Connecting…' };
  }
  if (!camera) {
    // A cold link to a camera this server does not have (or no longer has: a removed camera leaves the catalog). A
    // page that saw its camera removed says so itself (camera-page.ts).
    return { ...base, kind: 'missing', tone: 'off', pulse: false, chip: '', headline: 'This camera isn’t on this server', detail: null };
  }
  const stream = health ? streamFor(health) : null;
  // A stream is asked for only once the server says it has pictures to give (either stream live): before its health
  // says anything of the camera (one just added), and connecting, stalled, failing, offline or turned off, nothing is.
  const wantsStream = camera.enabled && stream?.state === 'live';
  const tile = tileState({ health, now, timeZone, offsetMs, drawnAt });
  // Offline (the server's word for every failure), as health says: said at once, over the dimmed last picture, even
  // while the last pictures are still counted as arriving. A Disabled camera has no camera view (camera-page.ts).
  const down = tile.tone === 'bad';
  if (unplayable && !down && !(pictured && arriving)) {
    // Neither stream plays here: said plainly, as a failure, not as a wait for a first picture that cannot come.
    return {
      ...base, kind: 'unplayable', tone: 'bad', pulse: false, chip: unplayable.chip, headline: unplayable.headline,
      detail: unplayable.detail, note: pictured ? DIMMED_NOTE : null, dimmed: pictured, wantsStream,
    };
  }
  if (pictured && arriving && !down) {
    return { ...base, kind: 'live', tone: 'live', pulse: false, chip: 'Live', headline: null, detail: null, wantsStream };
  }
  // Health says live, or nothing yet of this camera: the screen waits for pictures. A state this client does not
  // know is not waited on: it has its own words ("No state yet") below.
  const waiting = tile.tone === 'live' || (stream === null && tile.chip === null);
  if (waiting && pictured && waitingForSlot) {
    // The window waits for a slot, with the banner saying why: not the server's pictures stopping.
    return {
      ...base, kind: 'stopped', tone: 'slow', pulse: false, chip: 'Waiting', headline: 'Waiting for a slot',
      detail: null, note: DIMMED_NOTE, dimmed: true, wantsStream,
    };
  }
  if (waiting && pictured) {
    return {
      ...base, kind: 'stopped', tone: 'slow', pulse: false, chip: 'Waiting', headline: 'Waiting for pictures',
      detail: 'Pictures stopped arriving from the server.', note: DIMMED_NOTE, dimmed: true, wantsStream,
    };
  }
  if (waiting || (stream?.state === 'connecting' && !pictured)) {
    // Before the first picture: the camera's name and a quiet "Connecting…" (or "Still connecting…"), or "Waiting for
    // a slot" while this window waits for one.
    if (waitingForSlot) {
      return {
        ...base, kind: 'opening', tone: 'slow', pulse: true, chip: 'Waiting', headline: camera.name,
        detail: 'Waiting for a slot', wantsStream,
      };
    }
    return {
      ...base, kind: 'opening', tone: 'slow', pulse: true, chip: 'Connecting', headline: camera.name,
      detail: tile.detail ?? 'Connecting…', changesAt: tile.changesAt, wantsStream,
    };
  }
  const words = fullStateWords({ health, now, timeZone, offsetMs, drawnAt });
  return {
    kind: 'health', tone: tile.tone, pulse: tile.pulse, chip: tile.chip ?? '', headline: words.headline, detail: words.detail,
    note: pictured ? DIMMED_NOTE : null, dimmed: pictured, changesAt: tile.changesAt, wantsStream,
  };
}
