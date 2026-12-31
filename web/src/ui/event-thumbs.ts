// The session's thumbnail cache: one per sign-in with analysis, shared by every screen that draws event rows, so a snapshot fetched for the camera's list is not fetched again for the events browser. The session owns it: when the sign-in ends it is disposed with the session's loaders, every picture closed. With the page's diagnostics switch on (the browser tests), `window.swThumbs` gives what was asked for, and goes when the sign-in that made it ends; an ordinary page has no such hook.
import { diagnosticsOn, testHook } from '../test-hooks';
import type { SessionEvents } from './session';
import { decodeBitmap, snapshotFetcher, ThumbnailCache, type ThumbStats } from './events/thumbs';

const caches = new WeakMap<SessionEvents, ThumbnailCache>();

/** The cache for this sign-in's events, made on first use; none without analysis. A new sign-in has a new events handle and so a new, empty cache. */
export function thumbnailsFor(events: SessionEvents | null, origin: string): ThumbnailCache | null {
  if (!events) return null;
  let cache = caches.get(events);
  if (!cache) {
    const made = events.own(new ThumbnailCache({ fetch: snapshotFetcher(origin), decode: decodeBitmap }));
    cache = made;
    caches.set(events, made);
    // A camera that leaves the catalog takes its pictures with it.
    made.forgetCameras(events.live.goneCameras);
    const unwatch = events.live.watch((change) => { if (change.gone.length) made.forgetCameras(change.gone); });
    events.own({ dispose: unwatch });
    // Removed when this sign-in ends, unless a newer sign-in's hook has taken its place.
    if (__SW_TEST_HOOKS__ && diagnosticsOn()) events.own({ dispose: testHook('swThumbs', (): ThumbStats => made.stats) });
  }
  return cache;
}
