<!--
  A look at a day's video: the day as a bar, faint where there is video of it and
  filled as far as it has been looked at, so what can't be known is as plain as what is; how it is doing in words; and
  Pause and Cancel while it goes on.
-->
<script lang="ts">
  import type { Trial } from '../../lib/sw/api';
  import { barWords, checkWords, looking, onBar } from './try-day';

  let { trial, day, onpause, oncancel }: {
    trial: Trial;
    /** `dayName`'s. */
    day: string;
    onpause: (paused: boolean) => void;
    oncancel: () => void;
  } = $props();

  const check = $derived(trial.check!);
  const words = $derived(checkWords(trial, day));
  const HOURS = [0, 6, 12, 18, 24];
</script>

<div class="check" data-try-check={check.state}>
  {#if words}<p data-try-check-words>{words}</p>{/if}
  <div class="bar" role="img" aria-label={barWords(trial)}>
    {#each check.kept as span (span.start_us)}{@const at = onBar(span, trial)}<i class="kept" style:left="{at.left}%" style:width="{at.width}%"></i>{/each}
    {#each check.looked as span (span.start_us)}{@const at = onBar(span, trial)}<i class="looked" style:left="{at.left}%" style:width="{at.width}%"></i>{/each}
  </div>
  <div class="hours" aria-hidden="true">{#each HOURS as hour (hour)}<span>{String(hour).padStart(2, '0')}:00</span>{/each}</div>
  <div class="legend" aria-hidden="true"><span><i class="kept"></i>Video</span><span><i class="looked"></i>Checked</span></div>
  {#if looking(trial)}
    <div class="buttons">
      <button type="button" class="nf-btn" onclick={() => onpause(check.state !== 'paused')} data-try-check-pause>{check.state === 'paused' ? 'Continue' : 'Pause'}</button>
      <button type="button" class="nf-btn" onclick={oncancel} data-try-check-cancel>Cancel Check</button>
    </div>
  {/if}
</div>

<style>
  .check {
    display: flex;
    flex-direction: column;
    gap: var(--sw-3);
    min-width: 0;
  }

  p {
    margin: 0;
    font-size: var(--sw-size-small);
    line-height: 1.45;
    font-variant-numeric: tabular-nums;
    color: var(--sw-text-2);
  }

  .bar {
    position: relative;
    height: 14px;
    border-radius: 4px;
    overflow: hidden;
    background: var(--sw-base);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
  }

  .bar i {
    position: absolute;
    top: 0;
    bottom: 0;
    min-width: 1px;
  }

  .kept {
    background: color-mix(in srgb, var(--sw-recorded) 35%, transparent);
  }

  .looked {
    background: var(--sw-recorded);
  }

  .hours,
  .legend {
    display: flex;
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    color: var(--sw-text-2);
  }

  .hours {
    justify-content: space-between;
  }

  .legend {
    flex-wrap: wrap;
    gap: var(--sw-2) var(--sw-5);
  }

  .legend span {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
  }

  .legend i {
    width: 10px;
    height: 10px;
    border-radius: 2px;
  }

  .buttons {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-3);
  }
</style>
