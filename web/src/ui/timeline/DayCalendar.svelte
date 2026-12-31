<!-- "Go to a day": the last 30 days in weeks from Monday (camera-transport.ts, `calendar`). The popover around it is the parent's. -->
<script lang="ts">
  import { todayButton, type Calendar } from '../camera-transport';

  let { calendar, oldest, away = false, onpick }: {
    calendar: Calendar;
    /** The oldest footage's day and time in words, or empty while it is not known. */
    oldest: string;
    /** The hours in view have been moved away from the picture: picking its day brings them back. */
    away?: boolean;
    onpick: (key: string) => void;
  } = $props();

  const today = $derived(todayButton(calendar, away));
</script>

<div class="calendar">
  <div class="cal-head">
    {#if today}
      <button type="button" class="cal-today" disabled={!today.enabled} title={today.day.label} data-cal-today
        onclick={() => onpick(today.day.key)}>Today</button>
    {/if}
    <span class="cal-range">{calendar.range}</span>
  </div>
  <div class="cal-grid" role="grid" aria-label="The last 30 days">
    {#each ['M', 'T', 'W', 'T', 'F', 'S', 'S'] as weekday, i (i)}<span class="cal-weekday" aria-hidden="true">{weekday}</span>{/each}
    {#each calendar.weeks as week, w (w)}
      {#each week as cell, d (d)}
        {#if cell}
          <button type="button" class="cal-day" class:current={cell.current} class:today={cell.today}
            disabled={cell.state !== 'available'} aria-label={cell.label} aria-current={cell.current ? 'date' : undefined}
            title={cell.state === 'before-oldest' ? 'Before the oldest recording' : cell.state === 'future' ? undefined : cell.label}
            data-cal-day={cell.key} data-cal-state={cell.state}
            onclick={() => onpick(cell.key)}>{cell.day}</button>
        {:else}
          <span class="cal-blank" aria-hidden="true"></span>
        {/if}
      {/each}
    {/each}
  </div>
  <p class="cal-foot">Keeps the time of day.{oldest ? ` Oldest recording: ${oldest}.` : ''}</p>
</div>

<style>
  .calendar {
    display: flex;
    flex-direction: column;
    gap: 6px;
    /* Seven days of at least 32 px across, with the gaps. */
    width: calc(7 * var(--sw-hit-pointer) + 6 * 2px);
    max-width: calc(100vw - 38px);
    padding: 5px;
  }

  .cal-head {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    /* The weekdays' own room is enough under the button. */
    margin-bottom: -4px;
  }

  /* As the day control's buttons in the dock. */
  .cal-today {
    height: var(--sw-hit-pointer);
    min-width: 48px;
    padding: 0 8px;
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  .cal-today:is(:hover, :focus-visible) {
    background: var(--sw-control);
    color: var(--sw-text);
  }

  .cal-today:disabled {
    opacity: 0.4;
    cursor: default;
    pointer-events: none;
  }

  .cal-range,
  .cal-foot {
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-regular);
    color: var(--sw-text-3);
  }

  .cal-foot {
    margin: 0;
  }

  .cal-grid {
    display: grid;
    grid-template-columns: repeat(7, 1fr);
    gap: 2px;
  }

  .cal-weekday {
    padding: 2px 0;
    font-size: 10px;
    text-align: center;
    color: var(--sw-text-3);
  }

  .cal-day {
    height: var(--sw-hit-pointer);
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    cursor: pointer;
  }

  .cal-day:not(:disabled):is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .cal-day:disabled {
    color: var(--sw-text-3);
    opacity: 0.45;
    cursor: default;
  }

  .cal-day.today {
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .cal-day.current {
    background: var(--sw-accent-tint);
    color: var(--sw-accent-text);
    font-weight: var(--sw-weight-bold);
  }

  .cal-day.current:is(:hover, :focus-visible) {
    background: var(--sw-accent-tint-hover);
  }

  @media (pointer: coarse) {
    /* Seven days of 44 px across. */
    .calendar {
      width: calc(7 * var(--sw-hit-touch) + 6 * 2px);
    }

    .cal-today,
    .cal-day {
      height: var(--sw-hit-touch);
    }
  }
</style>
