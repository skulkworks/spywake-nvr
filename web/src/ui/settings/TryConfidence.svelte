<!--
  Try Another… on the two confidence rows (`AdvancedRows`): those rows save as the field is left, so this sheet is where
  a value can be looked at first, on a day that has been (`TryDay`), and then saved or not. On the defaults one camera
  is looked at at a time, chosen at the top, among those that follow the default. A higher value only takes away, so
  it can be told from what was kept; for a lower one the day's video has to be looked at again, which is asked for there. Save goes through the row's own
  save, and its outcome is said there.
-->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { useSettings } from './context';
  import { percentRange, percentText, percentValue, THRESHOLD_RANGE } from './detection';
  import SheetOffline from './SheetOffline.svelte';
  import { DayTrials, trialServer, yesterdayOf, type Opened, type TryState } from './try-day';
  import TryDay from './TryDay.svelte';
  import TryEvent from './TryEvent.svelte';
  import './notifications.css';

  let { which, saved, cameras, choose, onsave, onclose }: {
    which: 'min_confidence' | 'strong_confidence';
    /** The value in force, as a fraction. */
    saved: number;
    /** The cameras it can be tried on. */
    cameras: readonly { readonly id: string; readonly name: string }[];
    /** Every camera follows this value: the one to look at is chosen. */
    choose: boolean;
    onsave: (value: number) => void;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const { recorder, connection } = session;
  const settings = useSettings();
  const [low, high] = untrack(() => THRESHOLD_RANGE[which]);
  // What it was when the sheet opened: a change elsewhere meanwhile is met by the row's save.
  const was = untrack(() => saved);
  let typed = $state(percentText(was));
  let camera = $state(untrack(() => cameras[0]?.id ?? ''));
  const value = $derived(percentValue(typed, low, high));

  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const yesterday = yesterdayOf(session.serverNowUs(), untrack(() => timeZone));
  let day = $state(yesterday);
  let tried = $state.raw<TryState>({ kind: 'off' });
  let opened = $state.raw<Opened | null>(null);
  const trials = new DayTrials(trialServer(session.client), (next) => { tried = next; });
  onDestroy(() => trials.stop());

  const waiting = $derived(value === null ? percentRange(low, high)
    : !camera ? 'Every camera has its own value for this, so there is none to try it on.'
      : value === was ? `${percentText(was)}% is what is saved now. Type another to see what it would change.` : null);
  $effect(() => {
    if (waiting || value === null) return;
    const change = { confidence: { camera_id: camera, [which]: value } };
    const [when, basis] = [day, saved];
    untrack(() => trials.ask(when, change, basis));
  });

  const name = $derived(cameras.find((each) => each.id === camera)?.name);
  function save(event: SubmitEvent) {
    event.preventDefault();
    if (value === null || $connection.down || !settings.canWrite()) return;
    if (value !== was) onsave(value);
    else onclose();
  }
</script>

<SettingsDialog title={which === 'min_confidence' ? 'Try Another Minimum Confidence' : 'Try Another Confidence'} name="try-confidence" wide {onclose}>
  {#if $connection.down}<SheetOffline />{/if}
  <form onsubmit={save}>
    {#if choose && cameras.length}
      <label class="row">
        <span class="label">Camera to look at</span>
        <select class="nf-select" bind:value={camera} data-try-camera>
          {#each cameras as each (each.id)}<option value={each.id}>{each.name}</option>{/each}
        </select>
      </label>
    {/if}
    <label class="row">
      <span class="label">{which === 'min_confidence' ? 'Minimum confidence' : 'Confidence to start a box'}
        <span class="help">{choose ? 'Every camera without its own value' : name ?? 'This camera'} is at {percentText(was)}% now. Lower finds more, and is wrong more often.</span></span>
      <span class="number"><input class="nf-field" type="number" inputmode="decimal" min={low} max={high} step="any" value={typed}
        oninput={(event) => { typed = event.currentTarget.value; }} data-autofocus data-try-value />%</span>
    </label>
    <TryDay tried="confidence" state={tried} {trials} {day} {yesterday} {timeZone} withWhat={value === null ? 'at another confidence' : `at ${percentText(value)}%`} {waiting}
      onday={(next) => { day = next; }} onopen={(next) => { opened = next; }} />
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="nf-btn" onclick={onclose} data-try-cancel>Cancel</button>
      <button type="submit" class="nf-btn nf-main" disabled={value === null || $connection.down} data-try-save>Save</button>
    </div>
  </form>
</SettingsDialog>

{#if opened}
  <TryEvent {opened} onclose={() => { opened = null; }} />
{/if}

<style>
  form {
    display: flex;
    flex-direction: column;
    gap: var(--sw-5);
  }

  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-3) var(--sw-6);
  }

  .label {
    min-width: 0;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .help {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-regular);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .number {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .number input {
    width: 72px;
    text-align: right;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
  }

  @media (max-width: 699px), (pointer: coarse) {
    .number input,
    select {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
