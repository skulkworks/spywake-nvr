// Detection's attention in the Settings sidebar: a red dot while detection is
// Unavailable (a model installed and detection on, but no analysis running) and an amber one while it is Behind, from
// the configuration, each camera's analysis health and whether the server offers analysis, with
// Now's own check of `/info`; nothing otherwise, and nothing before the mirror's first snapshot or
// on a server without analysis settings.
import { derived, type Readable } from 'svelte/store';
import type { SessionStore } from '../session';
import { detectionAttention } from './detection';
import { analysisAvailableFor, detectorNowOf } from './detection-item';
import { NO_ATTENTION, type Attention } from './sections';

export function detectionAttentionFor(session: SessionStore): Readable<Attention> {
  return derived([session.catalog, session.health, session.entries, analysisAvailableFor(session)], ([catalog, health, entries, available]): Attention => {
    const now = detectorNowOf(catalog, health, entries, available);
    return now ? detectionAttention(now) : NO_ATTENTION;
  });
}
