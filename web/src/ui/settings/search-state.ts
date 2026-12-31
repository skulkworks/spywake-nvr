// How search in words is doing on the server (GET /status `search`), in words, for Settings → Detection.
import type { SearchStatus } from '../../lib/sw/api';
import { reachedText } from '../events/search';

/** The dot beside the words: green while events can be searched, amber where something is wrong, none while it gets ready. */
export type SearchNow = { readonly words: string; readonly tone: 'running' | 'behind' | 'starting' };

/** Null while the switch says all there is to say. `enabled`: the switch, which the server follows within seconds. */
export function searchNow(status: Pick<SearchStatus, 'state' | 'downloaded_percent' | 'searched_from_us'>, enabled: boolean, nowUs: number, timeZone: string): SearchNow | null {
  if (!enabled) return null;
  switch (status.state) {
    case 'ready': return { words: 'Ready', tone: 'running' };
    case 'filling': return {
      words: status.searched_from_us == null ? 'Going through older events' : `Going through older events: back to ${reachedText(status.searched_from_us, nowUs, timeZone)}`,
      tone: 'running',
    };
    case 'downloading': return { words: status.downloaded_percent == null ? 'Downloading' : `Downloading ${status.downloaded_percent}%`, tone: 'starting' };
    case 'unavailable': return { words: 'There is no search model for this server yet. It looks again every few hours.', tone: 'behind' };
    case 'failed': return { words: 'The search model couldn’t be downloaded or loaded. The server tries again by itself.', tone: 'behind' };
    default: return { words: 'Starting', tone: 'starting' };
  }
}
