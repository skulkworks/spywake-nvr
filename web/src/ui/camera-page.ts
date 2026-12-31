// The camera page around the camera view, as plain functions: whether the page shows
// the camera view, the disabled page or the removed message as the catalog changes under it, what the disabled page
// says and offers, and what the address keeps and drops on each change. CameraPage.svelte follows it; the events
// browser's player follows the same rules for an event of a Disabled camera (4.4).
import type { CameraState } from './cameras';
import { formatRoute, type Route } from './router';

/** What the page shows: the camera view (also its own "isn't on this server" and loading states), the disabled page, or that the camera is gone (`gonePageText`). */
export type PageMode = 'view' | 'disabled' | 'removed';

export type PageFollow = {
  readonly mode: PageMode;
  /** The camera's name as the page last read it, or null before the catalog has named it. */
  readonly name: string | null;
  /** The page has shown the camera view of this camera: a later disable is one that happened while it was open. */
  readonly viewed: boolean;
  /** The camera was disabled while the page was open ("‹Name› was disabled"), not before ("‹Name› is disabled"). */
  readonly changed: boolean;
};

export const PAGE_START: PageFollow = { mode: 'view', name: null, viewed: false, changed: false };

/**
 * `disabled`: the camera was disabled while the view showed it (the page writes the time on screen into the address
 * first); `enabled`: it is active again, so the camera view is made again by the address; `removed`: it left the
 * catalog while the page knew it, so `t` and `ev` leave the address.
 */
export type PageChange = 'none' | 'disabled' | 'enabled' | 'removed';

/**
 * The page after the catalog is read again: `camera` is the camera's catalog entry, or undefined when it is not in the
 * catalog. Nothing changes until the catalog has loaded (`loaded`). A removed camera never comes back (its ID is never
 * reused), so the removed message stays.
 */
export function followCamera(
  page: PageFollow, loaded: boolean, camera: { readonly name: string; readonly state: CameraState } | undefined,
): { page: PageFollow; change: PageChange } {
  if (!loaded || page.mode === 'removed') return { page, change: 'none' };
  if (!camera) {
    // A cold link to a camera that is not there is the camera view's own missing state; one the page knew was removed.
    if (page.name === null) return { page, change: 'none' };
    return { page: { ...page, mode: 'removed' }, change: 'removed' };
  }
  if (camera.state === 'disabled') {
    if (page.mode === 'disabled') return { page: page.name === camera.name ? page : { ...page, name: camera.name }, change: 'none' };
    const changed = page.viewed;
    return { page: { mode: 'disabled', name: camera.name, viewed: page.viewed, changed }, change: changed ? 'disabled' : 'none' };
  }
  const next: PageFollow = { mode: 'view', name: camera.name, viewed: true, changed: false };
  return { page: next, change: page.mode === 'disabled' ? 'enabled' : 'none' };
}

/**
 * Whether the page is a cold event link to a camera that is not there (`/camera/<id>?ev=`, the camera removed before
 * the page opened, or never on this server): the page then says "This event isn't available", as an event link to a
 * removed camera does everywhere. A page that saw its camera go says
 * it was removed instead.
 */
export function eventLinkMissing(input: { readonly loaded: boolean; readonly inCatalog: boolean; readonly page: PageFollow; readonly event: string | null }): boolean {
  return input.loaded && !input.inCatalog && input.page.mode === 'view' && input.page.name === null && input.event !== null;
}

export type DisabledPageText = {
  /** "‹Name› is disabled", or "‹Name› was disabled" when it changed while the page was open. */
  readonly headline: string;
  readonly detail: string;
  /** "See its events", for an admin or a person with the playback grant; null for a live-only viewer, who would see none of them. */
  readonly seeEvents: string | null;
  /** "Make it active in Settings", for an admin only. */
  readonly settings: string | null;
};

/** The page's two links, and its words once the camera is gone. The apps have the same (`CameraGone`). */
export const SEE_EVENTS = 'See its events';
export const MAKE_ACTIVE = 'Make it active in Settings';
export const removedPageText = (name: string) => ({ headline: `${name} was removed`, detail: 'Its footage and events are being deleted.' });
const NO_ACCESS = { headline: 'You no longer have access to this camera', detail: 'An administrator can give it back.' };

/**
 * What the page says of a camera that left the catalog while it was open. For a viewer it leaves in two ways: the
 * server keeps a removed camera in the grants of `/session`, and a camera whose access was taken away is gone from
 * them. Null until the grants are current (`ready`): a change of them resets the mirror, and they are read after it.
 */
export function gonePageText(
  name: string, cameraId: string, ready: boolean,
  session: { readonly role: string; readonly grants: readonly { readonly camera_id: string; readonly live: boolean; readonly playback: boolean }[] } | null,
): { readonly headline: string; readonly detail: string } | null {
  if (!session || !ready) return null;
  const granted = session.role === 'admin' || session.grants.some((grant) => grant.camera_id === cameraId && (grant.live || grant.playback));
  return granted ? removedPageText(name) : NO_ACCESS;
}
/** An event link to nothing this person can see. */
export const EVENT_NOT_HERE = { headline: 'This event isn’t available', detail: 'It may have been deleted, or this account can’t play back its camera.' };

/** What the disabled page says and offers. */
export function disabledPageText(input: {
  readonly cameraId: string; readonly name: string; readonly changed: boolean; readonly admin: boolean; readonly playback: boolean;
}): DisabledPageText {
  return {
    headline: `${input.name} ${input.changed ? 'was' : 'is'} disabled`,
    detail: 'It isn’t recording. Its past events are in Events, without playback.',
    seeEvents: input.admin || input.playback ? formatRoute({ screen: 'events', query: { cams: [input.cameraId], days: 'all' } }) : null,
    settings: input.admin ? SETTINGS_CAMERAS : null,
  };
}

/** Settings → Cameras, where an admin changes a camera's state. */
export const SETTINGS_CAMERAS = '/settings/cameras';

/** Whether the person may play the camera's recordings: an admin, or a grant with playback. */
export function mayPlayBack(session: { readonly role: string; readonly grants: readonly { readonly camera_id: string; readonly playback: boolean }[] } | null, cameraId: string): boolean {
  if (!session) return false;
  return session.role === 'admin' || session.grants.some((grant) => grant.camera_id === cameraId && grant.playback);
}

/**
 * The address when the camera is disabled under the view: away from live (`placeUs`, the time of the picture on
 * screen), that time goes into the address as `t`, so a reload or the camera made active again goes back there; a
 * selected event (`ev`) stays. Null when the address need not change (live, or not the camera's address).
 */
export function addressOnDisable(route: Route, cameraId: string, placeUs: number | null): string | null {
  if (route.screen !== 'camera' || route.id !== cameraId || placeUs === null || !Number.isFinite(placeUs) || placeUs < 0) return null;
  const t = Math.round(placeUs);
  if (route.query.t === t) return null;
  return formatRoute({ ...route, query: { ...route.query, t } });
}

/** The address when the camera is removed under the page: `t`, `ev` and the pick that goes with `ev` are dropped. Null when nothing changes. */
export function addressOnRemove(route: Route, cameraId: string): string | null {
  if (route.screen !== 'camera' || route.id !== cameraId) return null;
  const { t, ev, pick, ...rest } = route.query;
  if (t === undefined && ev === undefined && pick === undefined) return null;
  return formatRoute({ ...route, query: rest });
}

/** The capability of a server that makes a snapshot's main-stream rendition (docs/api.md). */
export const SNAPSHOT_MAIN_CAPABILITY = 'snapshots.main';
/** The widest rendition a server makes, and the snapshot's own widest width: asking above it makes a rendition. */
export const RENDITION_WIDTH = 1920;
const SNAPSHOT_WIDTH = 640;
/** Above the snapshot's own widths, the width asked for is rounded up to a step of this, so a window being resized asks again only at a few widths. */
const RENDITION_STEP = 320;

/**
 * The snapshot width the disabled page and the events player ask for, drawn `box` CSS px wide at `ratio` device
 * pixels a CSS px: the smallest stored width that covers it, as rows ask (`thumbWidth`); past every stored width, on a
 * server that makes renditions (`main`), the width it needs, rounded up to a step of 320 and at most 1920, which makes
 * the main-stream rendition the first time; otherwise the largest stored width. Until the box is laid out (`box` 0),
 * the largest stored width. Null when the server is to pick.
 */
export function largeSnapshotWidth(widths: readonly number[], box: number, ratio: number, main: boolean): number | null {
  const stored = widths.filter((width) => Number.isInteger(width) && width > 0);
  const largest = stored.length ? Math.max(...stored) : null;
  if (!(box > 0)) return largest;
  const need = Math.min(RENDITION_WIDTH, Math.ceil(box * Math.max(1, ratio)));
  const covering = stored.filter((width) => width >= need);
  if (covering.length) return Math.min(...covering);
  if (main && need > SNAPSHOT_WIDTH) return Math.min(RENDITION_WIDTH, Math.ceil(need / RENDITION_STEP) * RENDITION_STEP);
  return largest;
}

/** How wide the event's picture is drawn, in CSS px: the width there is, at most 960, and no taller than half the window at 16:9 (the picture's box in `EventSnapshot`). 0 until laid out. */
export function pictureBoxWidth(available: number, windowHeight: number): number {
  if (!(available > 0)) return 0;
  return Math.min(available, 960, Math.round((windowHeight * 0.5 * 16) / 9));
}

/** While the server says the rendition is being made (`pending`), how long before asking again, after `tries` asks: 2, 4, 8 and 16 s, then no more (the server gives a rendition 20 s at most). */
export function renditionRetryMs(tries: number): number | null {
  return tries < 4 ? 2_000 * 2 ** tries : null;
}

/**
 * Whether an ask again for a rendition being made that failed with `status` (null: no answer) keeps the retries going:
 * no answer, 429 and the server's errors pass, and the next try comes at its time. A 404, and any
 * answer that says what the picture is (`main`, `none`, `footage_gone`), end them.
 */
export function renditionRetryAfter(status: number | null): boolean {
  return status === null || status === 429 || status >= 500;
}

/**
 * What the event part of the disabled page shows (4.3), from the lookup of `ev` and the snapshot's fetch: nothing yet;
 * the snapshot with the event's headline and time; the headline and time with the class symbol and "No picture was
 * kept for this event." (no snapshot, or its picture answered 404); "Picture not available right now" while the
 * server cannot give it (a 503, no answer: asked for again); or "This event is no longer kept." (the incident
 * answered 404).
 */
export type EventPart = 'none' | 'loading' | 'picture' | 'no-picture' | 'unavailable' | 'gone';

/** `retrying`: asked for again after the server could not give it; the part still says it is not available. */
export type SnapshotState = 'none' | 'loading' | 'drawn' | 'missing' | 'unavailable' | 'retrying';

export function eventPart(lookup: 'idle' | 'loading' | 'found' | 'missing', snapshot: SnapshotState): EventPart {
  if (lookup === 'idle') return 'none';
  if (lookup === 'missing') return 'gone';
  if (lookup === 'loading') return 'loading';
  if (snapshot === 'none' || snapshot === 'missing') return 'no-picture';
  if (snapshot === 'unavailable' || snapshot === 'retrying') return 'unavailable';
  return snapshot === 'drawn' ? 'picture' : 'loading';
}

/**
 * What a snapshot fetch that brought no picture means: kept by no one only on a 404; anything else
 * (a 503 while its store is away, another refusal, no answer, a picture that would not decode) may pass, so it is
 * asked for again. `status` is null when no answer came.
 */
export function snapshotFailure(status: number | null): 'missing' | 'unavailable' {
  return status === 404 ? 'missing' : 'unavailable';
}

/** How long before a snapshot the server could not give is asked for again: 2 s, doubling, at most a minute. */
export function snapshotRetryMs(failures: number): number {
  return Math.min(60_000, 2_000 * 2 ** Math.max(0, failures));
}

export const EVENT_GONE = 'This event is no longer kept.';
export const NO_PICTURE = 'No picture was kept for this event.';
/** A snapshot the server could not give now (a 503, no answer): it is asked for again. */
export const PICTURE_UNAVAILABLE = 'Picture not available right now';
