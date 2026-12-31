<!--
  The link to the server over every screen: while reconnecting, a thin amber line
  under the top bar (at the window's top where there is no bar) and nothing more; once out of reach, the banner
  "Can't reach the server. Trying again in 4 s." with Retry now, its seconds counting down to the mirror's next try.
  Settings pages say it themselves under their titles, so there the banner is left out.
-->
<script lang="ts">
  import { offlineWords, type LinkKind } from './link-status';
  import { passFocus } from './pass-focus';

  let { kind, retryAt, place, banner = true, onretry, waiting = null }: {
    kind: LinkKind;
    /** When the next try starts, null while one is under way. */
    retryAt: number | null;
    /** Under the top bar, or at the window's top on a screen with none (the camera view). */
    place: 'bar' | 'top';
    /** Whether this screen shows the banner (not on Settings, which has its own). */
    banner?: boolean;
    onretry: () => void;
    /** While this window waits for a media slot (too many windows): what it says. Null otherwise. */
    waiting?: string | null;
  } = $props();

  let now = $state(Date.now());
  // The seconds count only while the banner is up: this stays mounted for the whole sign-in.
  $effect(() => {
    if (kind !== 'offline' || !banner) return;
    now = Date.now();
    const tick = setInterval(() => { now = Date.now(); }, 250);
    return () => clearInterval(tick);
  });
  const words = $derived(offlineWords(retryAt, now));
</script>

{#if kind === 'reconnecting'}
  <div class="line {place}" data-link-line aria-hidden="true"></div>
{:else if kind === 'offline' && banner}
  <div class="banner {place}" role="alert" data-link-banner>
    <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M10 3.5 17.5 16.5h-15z" /><path d="M10 8.5v3.5M10 14.3v.2" /></svg>
    <p><b>{words.headline}</b> <span data-link-retry aria-hidden="true">{words.retry}</span></p>
    <button type="button" class="btn" data-link-retry-now use:passFocus onclick={onretry}>Retry now</button>
  </div>
{:else if waiting && banner}
  <div class="banner {place}" role="status" data-windows-banner>
    <svg class="ic waiting" viewBox="0 0 20 20" aria-hidden="true"><rect x="2.5" y="4" width="11" height="8.5" rx="1.5" /><path d="M6.5 15.5h9a2 2 0 0 0 2-2V7.5" /></svg>
    <p>{waiting}</p>
  </div>
{/if}

<style>
  /* A 2 px amber line with a moving stretch in it, as the mockup draws it; still under reduced motion. */
  /* Both are placed in the frame's anchor just under the top bar (or at the frame's top with no bar). */
  .line {
    position: absolute;
    left: 0;
    right: 0;
    height: 2px;
    overflow: hidden;
    z-index: 30;
    pointer-events: none;
    background: color-mix(in srgb, var(--sw-slow) 30%, transparent);
  }

  .line.bar { top: 0; }
  .line.top { top: env(safe-area-inset-top); }

  .line::before {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    width: 30%;
    background: var(--sw-slow);
    animation: sw-link-slide 1.2s linear infinite;
  }

  @keyframes sw-link-slide {
    from { left: -30%; }
    to { left: 100%; }
  }

  .banner {
    position: absolute;
    left: max(var(--sw-4), env(safe-area-inset-left));
    right: max(var(--sw-4), env(safe-area-inset-right));
    z-index: 30;
    max-width: 640px;
    margin: 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px var(--sw-4) 8px 12px;
    border-radius: 10px;
    background: var(--sw-glass-strong);
    -webkit-backdrop-filter: blur(12px);
    backdrop-filter: blur(12px);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline-strong);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
  }

  .banner.bar { top: var(--sw-4); }
  /* Clear of the camera overlay's row (back, the name, the state chip). */
  .banner.top { top: calc(env(safe-area-inset-top) + 56px); }

  p {
    margin: 0;
    flex: 1;
    line-height: 1.45;
  }

  b {
    font-weight: var(--sw-weight-semibold);
  }

  .ic {
    width: 18px;
    height: 18px;
    flex: none;
    fill: none;
    stroke: var(--sw-bad);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* Waiting for a slot is no fault: amber, as a wait is elsewhere. */
  .ic.waiting {
    stroke: var(--sw-slow);
  }

  .btn {
    flex: none;
    min-height: 28px;
    padding: 0 11px;
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: 12.5px;
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .line::before {
      animation: none;
      left: 0;
      width: 100%;
    }
  }
</style>
