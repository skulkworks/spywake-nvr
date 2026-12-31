// What every Recording page sets up when it opens: its scope inside the Settings
// lifetime, the mirror's layers and locations, the server's storage figures from Settings' shared `/status` feed, and an item writer
// for the target its rows change, told of every mirror change. Call these while a component is being made.
import { onDestroy } from 'svelte';
import { derived, get, type Readable } from 'svelte/store';
import type { Status } from '../../lib/sw/api';
import { useSession } from '../session-context';
import { useSettings } from './context';
import { ItemWriter, type Item } from './engine';
import type { Target } from './recording';
import { connectedLocations, recordingMirror, type RecordingMirror } from './recording-data';
import { policyAdapter } from './recording-writes';
import { usePage, type Scope } from './scope';
import { statusFeedFor } from './storage-data';

/** The item a target's rows write, as the mirror has it. */
export function itemOf(target: Target, mirror: RecordingMirror): Item<unknown> | null {
  if (target.kind === 'defaults') return mirror.defaults;
  if (target.kind === 'preset') return mirror.presets.get(target.id) ?? null;
  return mirror.cameras.get(target.id) ?? null;
}

type RecordingContext = {
  readonly mirror: Readable<RecordingMirror>;
  readonly status: Readable<Status | null>;
  readonly connected: Readable<ReadonlyMap<string, boolean>>;
  /** The page's scope: what it begins is never sent after the page goes, or after this sign-in ends. */
  readonly scope: () => Scope;
};

/** A Recording page's scope, mirror and status. */
export function recordingContext(): RecordingContext {
  const session = useSession();
  const page = usePage();
  const mirror = derived(session.entries, recordingMirror);
  // The server's figures from Settings' one `/status` feed, which Storage's sidebar dot also reads: no second poll.
  const status = derived(statusFeedFor(session), (figures) => figures.status);
  return { mirror, status, connected: connectedLocations(status), scope: () => page.current() };
}

/** An item writer for `target` in the page's scope, observing the mirror while the page is open. */
export function policyWriter(context: RecordingContext, target: Target): ItemWriter<unknown> {
  const session = useSession();
  const writer = new ItemWriter(policyAdapter(session.client, target, () => itemOf(target, get(context.mirror))),
    context.scope().context(useSettings().engine), itemOf(target, get(context.mirror)));
  onDestroy(context.mirror.subscribe((mirror) => {
    const item = itemOf(target, mirror);
    if (item) writer.observe(item);
  }));
  return writer;
}
