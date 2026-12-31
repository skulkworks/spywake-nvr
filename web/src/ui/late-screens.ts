// Settings and the Events tab are not in the first script, so the grid and a camera don't wait for them. Each is
// fetched when it is opened, or ahead of that once the first pictures have had their time (`fetchAhead`), so a press
// on its tab shows it at once. A page left open while the server was updated asks for a file that is no longer there:
// it loads itself again at the address asked for (`recover`).
import { writable } from 'svelte/store';

const FILES = {
  events: async () => (await import('./EventsScreen.svelte')).default,
  settings: async () => (await import('./settings/SettingsScreen.svelte')).default,
};
export type LateScreen = keyof typeof FILES;

/** The screens that have come. */
export const lateScreens = writable<{ [Name in LateScreen]?: Awaited<ReturnType<(typeof FILES)[Name]>> }>({});

export const isLate = (screen: string): screen is LateScreen => Object.hasOwn(FILES, screen);

export async function fetchScreen(name: LateScreen): Promise<void> {
  const screen = await FILES[name]();
  lateScreens.update((all) => ({ ...all, [name]: screen }));
}

/** Fetches both when the browser has nothing else to do; one that doesn't come is fetched again when it is opened. */
export function fetchAhead(): () => void {
  const go = () => { for (const name of Object.keys(FILES) as LateScreen[]) fetchScreen(name).catch(() => {}); };
  // Safari has no requestIdleCallback.
  const timer = setTimeout(() => { if ('requestIdleCallback' in window) requestIdleCallback(go, { timeout: 2_000 }); else go(); }, 2_000);
  return () => clearTimeout(timer);
}

/** Why a screen isn't there: the server doesn't answer, or it does and the screen's files still don't come. */
export type Missing = 'offline' | 'failed';

const RELOADED = 'sw.reloaded';
const browser = {
  answers: () => fetch('/', { method: 'HEAD', cache: 'no-store' }).then((reply) => reply.ok, () => false),
  /** The build this page runs: its script's own address. */
  build: import.meta.url,
  storage: (): Pick<Storage, 'getItem' | 'setItem'> => sessionStorage,
  reload: () => location.reload(),
};

/**
 * A screen's files didn't come. While the server answers and `mayReload` allows it, the page loads itself again, once
 * for each build in this tab, so files that never come can't keep it reloading. Returns what to say otherwise.
 */
export async function recover(mayReload: () => boolean, page = browser): Promise<Missing | null> {
  if (!(await page.answers())) return 'offline';
  if (!mayReload()) return 'failed';
  try {
    if (page.storage().getItem(RELOADED) === page.build) return 'failed';
    page.storage().setItem(RELOADED, page.build);
  } catch {
    return 'failed';
  }
  page.reload();
  return null;
}
