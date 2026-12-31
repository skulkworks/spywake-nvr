<!--
  The red banner under a server page's title while the event socket is down: "Can't reach the
  server. Settings can't be changed until it answers. Trying again in 4 s." with Retry Now. The seconds count down
  from when the mirror said it would try again.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import { NOT_ANSWERING, NOT_ANSWERING_DETAIL, retryText } from './lines';

  let { retryAt, onretry }: { retryAt: number | null; onretry: () => void } = $props();

  let now = $state(Date.now());
  const tick = setInterval(() => { now = Date.now(); }, 250);
  onDestroy(() => clearInterval(tick));
</script>

<div class="banner" role="alert" data-offline-banner>
  <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M10 3.5 17.5 16.5h-15z" /><path d="M10 8.5v3.5M10 14.3v.2" /></svg>
  <p><b>{NOT_ANSWERING}</b> {NOT_ANSWERING_DETAIL} <span data-offline-retry>{retryText(retryAt, now)}</span></p>
  <button type="button" class="btn" onclick={onretry}>Retry Now</button>
</div>

<style>
  .banner {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 14px 0 18px;
    padding: 10px var(--sw-5) 10px 14px;
    border-radius: 10px;
    background: rgba(214, 69, 69, 0.1);
    box-shadow: inset 0 0 0 1px rgba(214, 69, 69, 0.35);
    font-size: var(--sw-size-small);
  }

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

  @media (max-width: 699px) {
    .banner {
      flex-wrap: wrap;
    }
  }
</style>
