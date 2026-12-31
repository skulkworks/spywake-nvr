// The installation's analysis item as Detection's pages read and write it: from the admin
// mirror, through one `ItemWriter` per page and the shared analysis adapter. Each page (Detection, its Advanced
// detection) makes its own in its own scope, so leaving one ends its pending work.
import { derived, get, writable, type Readable } from 'svelte/store';
import type { AnalysisSettings, Health } from '../../lib/sw/api';
import type { MirrorState } from '../../lib/sw/mirror';
import { itemIn } from '../mirror-items';
import type { CatalogCamera } from '../cameras';
import type { Recorder, SessionStore } from '../session';
import { analysisAdapter, type AnalysisClient } from './analysis-writes';
import { detectorNow, type DetectorNow } from './detection';
import { ItemWriter, type EngineContext } from './engine';

/** A writer for the installation's analysis item, belonging to `context` (the page's scope). */
export function analysisWriter(client: AnalysisClient, entries: Readable<MirrorState | null>, recorder: Readable<Recorder | null>,
  context: EngineContext): ItemWriter<AnalysisSettings> {
  const mirrored = () => itemIn(get(entries), 'analysis');
  const timedStills = () => get(recorder)?.info.capabilities.includes('stills.timed') ?? false;
  return new ItemWriter<AnalysisSettings>(analysisAdapter(client, mirrored, timedStills), context, mirrored());
}

/** Whether the server offers analysis: yes, no, or being checked (`/info` read again). */
export type Availability = 'yes' | 'no' | 'checking';

/**
 * Whether the server offers analysis. `/info` says so (`analysis.v1`), but it is read at sign-in
 * and on a refresh, so it can lag the mirror: when the installed packages or the health show analysis that `/info`
 * doesn't, `/info` is read once (`refresh`), and again only when what the mirror shows changes; never a poll. Health
 * that shows analysis counts at once; packages alone are being checked until the read is back.
 */
export class AnalysisCheck {
  #asking: string | null = null;
  #checked: string | null = null;

  /** `refresh` reads `/info` again; `changed` is told when a read is back. */
  constructor(private readonly refresh: () => Promise<void>, private readonly changed: () => void) {}

  /** `capable`: `/info` has `analysis.v1`; `installed`: the installed packages' keys ('' for none); `analysing`: health shows analysis. */
  state(capable: boolean, installed: string, analysing: boolean): Availability {
    if (capable) return 'yes';
    if (!installed && !analysing) return 'no';
    const key = `${installed}|${analysing}`;
    if (this.#checked === key) return analysing ? 'yes' : 'no';
    if (this.#asking !== key) {
      this.#asking = key;
      void this.refresh().catch(() => {}).finally(() => {
        if (this.#asking !== key) return;
        this.#asking = null;
        this.#checked = key;
        this.changed();
      });
    }
    return analysing ? 'yes' : 'checking';
  }
}

/** Health that shows analysis on some camera (any state but failed). */
const analysingIn = (health: ReadonlyMap<string, Health>) =>
  [...health.values()].some((each) => each.analysis && each.analysis.state !== 'failed');

const availability = new WeakMap<SessionStore, Readable<Availability>>();

/** The session's one `AnalysisCheck`, as a store: Detection's Now and its sidebar dot share it, so one read serves both. */
export function analysisAvailableFor(session: SessionStore): Readable<Availability> {
  const known = availability.get(session);
  if (known) return known;
  const checked = writable(0);
  const check = new AnalysisCheck(() => session.refresh(), () => checked.update((count) => count + 1));
  const store = derived([session.recorder, session.entries, session.health, checked], ([recorder, entries, health]) => {
    const models = itemIn(entries, 'analysis')?.value.models ?? [];
    return check.state(!!recorder?.info.capabilities.includes('analysis.v1'), models.map((model) => `${model.name}@${model.version}`).join(','), analysingIn(health));
  });
  availability.set(session, store);
  return store;
}

/**
 * What the detector is doing now, for Detection's Now row and its sidebar dot: each camera with
 * whether detection is on for it (its own `enabled`, otherwise the defaults'), its health, and whether the server
 * offers analysis now (`AnalysisCheck`). Null before the catalog and the analysis item are known.
 */
export function detectorNowOf(catalog: readonly CatalogCamera[] | null, health: ReadonlyMap<string, Health>, entries: MirrorState | null,
  available: Availability): DetectorNow | null {
  const analysis = itemIn(entries, 'analysis');
  if (!catalog || !analysis) return null;
  const cameras = catalog.map((camera) => ({
    name: camera.name,
    state: camera.state,
    health: health.get(camera.id),
    enabled: (itemIn(entries, 'camera_analysis', camera.id)?.value.enabled ?? analysis.value.defaults.enabled) !== false,
    own: (itemIn(entries, 'camera_analysis', camera.id)?.value.detected_by ?? analysis.value.defaults.detected_by) === 'camera',
  }));
  return detectorNow(cameras, analysis.value.models?.length ?? 0, available === 'checking' ? 'checking' : available === 'yes', analysis.value);
}
