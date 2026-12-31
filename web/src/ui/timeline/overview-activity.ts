// The all-cameras timeline's activity query (the density strips): what the sheet hands to ActivityBuckets, which
// asks one request per local day for every row's camera at the query's bucket length. Each new bucket length or day
// is a new request, so a query that changes at every step of a slider drag or a pan would start a full day's request
// for every camera at each one. The first query goes at once; after it, a query waits until the view has been still
// OVERVIEW_SETTLE_MS, as coverage does. A change of cameras (the hold for a grants change names none, and its end, a
// grants or visibility refresh, names the playable set again) goes at once and replaces whatever was waiting, so no
// request names a camera that is no longer wanted. Plain TypeScript with no Svelte, DOM or global timers.
import type { ActivityBucketsQuery } from '../events/counts';
import type { Clock } from './coverage-loader';
import { OVERVIEW_SETTLE_MS } from './overview-loader';

export class SettledActivityQuery {
  private readonly target: { setQuery(query: ActivityBucketsQuery): void };
  private readonly clock: Clock;
  /** The cameras of the last query set, sent or waiting; null before the first. */
  private cameras: readonly string[] | null = null;
  private cancel: (() => void) | null = null;
  private disposed = false;

  constructor(target: { setQuery(query: ActivityBucketsQuery): void }, clock: Clock) {
    this.target = target;
    this.clock = clock;
  }

  /** The first query, and one with other cameras, goes at once; any other replaces the one waiting and goes once the view has been still OVERVIEW_SETTLE_MS. */
  set(query: ActivityBucketsQuery): void {
    if (this.disposed) return;
    this.cancel?.();
    this.cancel = null;
    const camerasChanged = !this.cameras || !sameCameras(this.cameras, query.cameras);
    this.cameras = query.cameras;
    if (camerasChanged) {
      this.target.setQuery(query);
      return;
    }
    this.cancel = this.clock.after(OVERVIEW_SETTLE_MS, () => {
      this.cancel = null;
      this.target.setQuery(query);
    });
  }

  dispose(): void {
    this.disposed = true;
    this.cancel?.();
    this.cancel = null;
  }
}

function sameCameras(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((id, i) => id === b[i]);
}
