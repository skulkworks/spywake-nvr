<!--
  The buttons over the grid at a past time while the all-cameras timeline is closed, as in the apps: back to an event, play or
  pause, on to the next, and Go live. The timeline has the same ones when it is open, and the time itself is in the top bar.
-->
<script lang="ts">
  import { ICONS } from './grid-icons';
  import { passFocus } from './pass-focus';

  let { playing, steps, onplay, onstep, onlive }: {
    playing: boolean;
    /** What ‹ and › go between (events, or on a server without them recordings), and whether each has somewhere to go. */
    steps: { readonly events: boolean; readonly previous: boolean; readonly next: boolean };
    onplay: () => void;
    onstep: (direction: 'previous' | 'next') => void;
    onlive: () => void;
  } = $props();

  const word = $derived(steps.events ? 'event' : 'recording');
  const PASS = ['a.tile'];
</script>

<div class="strip" role="group" aria-label="Playback" data-grid-strip>
  <button type="button" class="icon" aria-label="Previous {word}" aria-keyshortcuts="[" title="Previous {word} ([)" disabled={!steps.previous} use:passFocus={PASS} onclick={() => onstep('previous')}>
    <svg viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.previousEvent} /></svg>
  </button>
  <button type="button" class="icon raised" aria-label={playing ? 'Pause' : 'Play'} aria-keyshortcuts="Space" title="{playing ? 'Pause' : 'Play'} (Space)" use:passFocus={PASS} onclick={onplay}>
    <svg viewBox="0 0 20 20" aria-hidden="true">
      {#if playing}<rect x="5.5" y="4.5" width="3" height="11" rx="1" /><rect x="11.5" y="4.5" width="3" height="11" rx="1" />{:else}<path d="M6.5 4.5v11l9-5.5z" />{/if}
    </svg>
  </button>
  <button type="button" class="icon" aria-label="Next {word}" aria-keyshortcuts="]" title="Next {word} (])" disabled={!steps.next} use:passFocus={PASS} onclick={() => onstep('next')}>
    <svg viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.nextEvent} /></svg>
  </button>
  <button type="button" class="raised live" use:passFocus={PASS} onclick={onlive}>Go live</button>
</div>

<style>
  .strip {
    --height: 32px;
    flex: none;
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--sw-1);
    padding: 0 10px;
    background: var(--sw-chrome);
  }

  button {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    height: var(--height);
    padding: 0;
    border: 0;
    border-radius: var(--sw-r-control);
    background: transparent;
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
  }

  .icon {
    width: var(--height);
  }

  .live {
    margin-left: var(--sw-3);
    padding: 0 var(--sw-5);
  }

  .raised {
    background: var(--sw-control);
  }

  /* A control with the keyboard's focus looks as it does under the pointer: never a ring. */
  button:not(:disabled):is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  svg {
    width: 21px;
    height: 21px;
    fill: currentColor;
  }

  @media (pointer: coarse) {
    .strip {
      --height: var(--sw-hit-touch);
    }
  }
</style>
