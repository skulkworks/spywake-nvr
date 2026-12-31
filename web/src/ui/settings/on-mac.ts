// What Settings → Server and Settings → Storage share for what is set on the server's computer: `/server-settings`, Copy
// Command, and commands in the help lines. Call the `use` functions while a component is being made.
import { onDestroy } from 'svelte';
import { writable, type Writable } from 'svelte/store';
import type { ServerSettings } from '../../lib/sw/api';
import { useSession } from '../session-context';
import type { PageScope } from './scope';

/**
 * `/server-settings`, null until it answers: read when the page opens and each time the server answers again, since the
 * footage cap changes while the server runs and nothing announces it.
 */
export function useServerSettings(page: PageScope): Writable<ServerSettings | null> {
  const session = useSession();
  const settings = writable<ServerSettings | null>(null);
  let stop = () => {};
  const unsubscribe = session.connection.subscribe(({ down }) => {
    stop();
    if (down) return;
    const scope = page.current();
    const controller = new AbortController();
    const off = scope.onEnd(() => controller.abort());
    stop = () => {
      off();
      controller.abort();
    };
    void session.client.serverSettings(controller.signal).then((result) => {
      if (!scope.alive || controller.signal.aborted) return;
      if (result.ok) settings.set(result.value);
      else if (result.kind === 'api' && result.status === 403) void session.checkAccess();
    });
  });
  onDestroy(() => {
    unsubscribe();
    stop();
  });
  return settings;
}

/** Copies a text to the clipboard; `copied` holds it for 2 s, for its button to say so. */
export function useCopy() {
  const copied = writable<string | null>(null);
  let timer: ReturnType<typeof setTimeout> | undefined;
  onDestroy(() => clearTimeout(timer));
  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied.set(text);
      clearTimeout(timer);
      timer = setTimeout(() => copied.set(null), 2_000);
    } catch {
      copied.set(null);
    }
  }
  return { copied, copy };
}

/** Text with `code` spans between backticks, as the help lines write commands. */
export const codeParts = (text: string) => text.split('`').map((part, i) => ({ code: i % 2 === 1, part }));
