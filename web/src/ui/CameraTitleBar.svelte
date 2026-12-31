<script lang="ts">
  // The bar over a camera's picture, as the Mac app's title bar on its camera screen: the window's bar (WindowBar), as
  // over the grid, with the camera's tools (`children`) on the right. It says the person is still in the app and where,
  // and fades with the buttons under it. It spans the window, so a tool stays where it is when the events come up
  // beside the picture. A phone has none, as the iPhone app has none. Short of room (`bar-fit.ts`) it gives up the
  // room its tools keep for those the grid alone has, the brand's word, then the tools F and I also do (CameraTools).
  // It is as tall as its text needs, and says so on the frame (`--camera-bar-h`) for what stands under it.
  import { untrack, type Snippet } from 'svelte';
  import { endsPast } from './bar-fit';
  import { todayCountFor } from './events-tab';
  import { useSession } from './session-context';
  import type { PlainMotionSetting } from './timeline/events';
  import WindowBar from './WindowBar.svelte';

  let { shown, motion = 'fade', settingsHref = null, plainMotion = 'faint', onfit, children }: {
    shown: boolean;
    motion?: 'fade' | 'none';
    /** The camera's page in Settings; null for someone who may not open it, who gets their own. */
    settingsHref?: string | null;
    plainMotion?: PlainMotionSetting;
    /** The bar was fitted, or is taller or shorter: a menu under one of its buttons may have to move. */
    onfit?: () => void;
    /** The camera's tools, given the settings to put first. */
    children: Snippet<[gear: Snippet]>;
  } = $props();

  const session = useSession();
  const recorder = session.recorder;
  const sessionEvents = session.events;
  const cameraEvents = $derived($recorder?.info.capabilities.includes('incidents.camera_events') ?? false);
  let todayCount = $state<number | null>(null);
  $effect(() => {
    const events = $sessionEvents, value = $recorder;
    if (!events || !value) return;
    return todayCountFor(events, value.info.timezone, () => session.serverNowUs(), (count) => { todayCount = count; }, plainMotion, undefined, cameraEvents);
  });

  const STEPS = ['slots', 'brand', 'performance', 'full-screen'];
  const over = (bar: HTMLElement) => endsPast(bar, [bar.lastElementChild!]);
  let bar = $state<HTMLElement>();
  let tall = 0;
  function moved() {
    if (!bar) return;
    if (tall !== bar.offsetHeight) bar.closest<HTMLElement>('.sw-frame')?.style.setProperty('--camera-bar-h', `${tall = bar.offsetHeight}px`);
    const focused = document.activeElement;
    if (focused && bar.contains(focused) && focused.getClientRects().length === 0) bar.closest<HTMLElement>('main[data-screen]')?.focus({ preventScroll: true });
    onfit?.();
  }
  $effect(() => {
    const frame = bar?.closest<HTMLElement>('.sw-frame');
    untrack(moved);
    return () => { frame?.style.removeProperty('--camera-bar-h'); };
  });
</script>

<WindowBar
  bind:bar
  over
  hidden={!shown}
  current="cameras"
  events={$sessionEvents !== null}
  count={todayCount}
  settings={settingsHref ? { href: settingsHref, label: 'Camera settings' } : { href: '/settings', label: 'Settings' }}
  steps={STEPS}
  isOver={over}
  onfit={moved}
  data-motion={motion}
  data-camera-bar=""
  {children}
/>

<style>
  /* The link's banner hangs clear of this bar and the row under it, as tall as CameraScreen measures it. */
  :global(.sw-frame:has([data-camera-bar]) .banner.top) {
    top: calc(var(--camera-row-bottom, calc(var(--camera-bar-h, calc(var(--sw-bar) + env(safe-area-inset-top))) + 48px)) + 12px);
  }
</style>
