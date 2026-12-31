<!--
  Under a day's events in an area search: what else moved there on that day, in one closed row, plain motion too where the list doesn't show it. Opened, it is asked of the
  server and listed plainly, newest first; choosing one plays from there.
-->
<script lang="ts">
  import { AREA_WORDS, recordedSince } from './area-search';
  import type { MovementState } from './area-movement';
  import { formatDuration, formatTime, type LocalDayKey } from './timeline/timezone';

  let { state, motion, day, nowUs, timeZone, ontoggle, onretry, onpick }: {
    state: MovementState;
    /** Plain motion is part of it. */
    motion: boolean;
    day: LocalDayKey;
    nowUs: number;
    timeZone: string;
    ontoggle: () => void;
    onretry: () => void;
    onpick: (startUs: number) => void;
  } = $props();

  const since = $derived(state.kind === 'listed' ? recordedSince(state.recordedFromUs, day, nowUs, timeZone, motion) : null);
</script>

<section class="other" data-other-movement={state.kind} data-day={day}>
  <button type="button" class="row head" aria-expanded={state.kind !== 'closed'} onclick={ontoggle} data-other-movement-toggle>
    <svg viewBox="0 0 12 12" class:open={state.kind !== 'closed'} aria-hidden="true"><path d="M4.5 2.5 8 6l-3.5 3.5" /></svg>
    <span class="what"><span class="name">{AREA_WORDS.otherMovement}</span>{#if since}<span class="since" data-recorded-since>{since}</span>{/if}</span>
    {#if state.kind === 'listed'}<span class="count" data-other-movement-count>{state.entries.length}</span>{/if}
  </button>
  {#if state.kind === 'loading'}
    <p class="note">Loading…</p>
  {:else if state.kind === 'failed'}
    <p class="note">{AREA_WORDS.movementFailed} <button type="button" class="again sw-link" onclick={onretry}>{AREA_WORDS.tryAgain}</button></p>
  {:else if state.kind === 'listed' && !state.entries.length}
    <p class="note">{AREA_WORDS.noOtherMovement}</p>
  {:else if state.kind === 'listed'}
    <ul>
      {#each state.entries as entry (entry.startUs)}
        <li>
          <button type="button" class="row stretch" onclick={() => onpick(entry.startUs)} data-movement={entry.startUs}>
            <span class="time">{formatTime(entry.startUs, timeZone, true)}</span>
            <span class="length">{formatDuration(entry.endUs - entry.startUs)}</span>
          </button>
        </li>
      {/each}
    </ul>
  {/if}
</section>

<style>
  .other {
    border-top: 1px solid var(--sw-hairline);
    font-size: var(--sw-size-small);
  }

  .row {
    display: flex;
    align-items: center;
    gap: var(--sw-3);
    width: 100%;
    min-height: var(--sw-hit-pointer);
    padding: var(--sw-2) var(--sw-5);
    border: 0;
    background: transparent;
    color: var(--sw-text);
    font: inherit;
    text-align: left;
    cursor: pointer;
    touch-action: manipulation;
  }

  .row:is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .head {
    min-height: 40px;
  }

  .head svg {
    flex: none;
    width: 12px;
    height: 12px;
    fill: none;
    stroke: var(--sw-text-2);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
    transition: rotate var(--sw-t-micro) var(--sw-ease-out);
  }

  .head svg.open {
    rotate: 90deg;
  }

  .what {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .name {
    font-weight: var(--sw-weight-semibold);
  }

  .since {
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
  }

  .count,
  .length {
    color: var(--sw-text-2);
    font-variant-numeric: tabular-nums;
  }

  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  /* A windy day has hundreds. */
  li {
    content-visibility: auto;
    contain-intrinsic-size: auto 32px;
  }

  .stretch {
    padding-left: calc(var(--sw-5) + 12px + var(--sw-3));
  }

  .time {
    flex: 1;
    font-variant-numeric: tabular-nums;
  }

  .note {
    margin: 0;
    padding: var(--sw-2) var(--sw-5) var(--sw-4) calc(var(--sw-5) + 12px + var(--sw-3));
    color: var(--sw-text-2);
  }

  .again {
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    cursor: pointer;
  }

  @media (pointer: coarse) {
    .row {
      min-height: var(--sw-hit-touch);
    }

    li {
      contain-intrinsic-size: auto 44px;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .head svg {
      transition: none;
    }
  }
</style>
