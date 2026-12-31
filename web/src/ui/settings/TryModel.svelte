<!--
  Try on Yesterday in the sheet that asks whether to change the detector (`DetectionMain`): what the other model would
  have found on one camera, chosen here, on a day that has been. Only that day's video can tell, so it is asked for with
  its own button (`TryDay`).
-->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { useSession } from '../session-context';
  import { DayTrials, trialServer, yesterdayOf, type Opened, type TryState } from './try-day';
  import TryDay from './TryDay.svelte';
  import TryEvent from './TryEvent.svelte';
  import './notifications.css';

  let { model, name, cameras }: {
    /** The installed model, `name@version`. */
    model: string;
    /** As the sheet's title names it. */
    name: string;
    cameras: readonly { readonly id: string; readonly name: string }[];
  } = $props();

  const session = useSession();
  const { recorder } = session;
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const yesterday = yesterdayOf(session.serverNowUs(), untrack(() => timeZone));
  let day = $state(yesterday);
  let trying = $state(false);
  let camera = $state(untrack(() => cameras[0]?.id ?? ''));
  let tried = $state.raw<TryState>({ kind: 'off' });
  let opened = $state.raw<Opened | null>(null);
  const trials = new DayTrials(trialServer(session.client), (next) => { tried = next; });
  onDestroy(() => trials.stop());
  $effect(() => {
    if (!trying) return;
    const [when, change] = [day, { model: { camera_id: camera, model } }];
    untrack(() => trials.ask(when, change));
  });
  function hide() {
    trying = false;
    trials.stop();
  }
</script>

{#if trying}
  <label class="row">
    <span>Camera to look at</span>
    <select class="nf-select" bind:value={camera} data-try-camera>
      {#each cameras as each (each.id)}<option value={each.id}>{each.name}</option>{/each}
    </select>
  </label>
  <TryDay tried="model" state={tried} {trials} {day} {yesterday} {timeZone} withWhat="with {name}" ondone={hide}
    onday={(next) => { day = next; }} onopen={(next) => { opened = next; }} />
{:else}
  <button type="button" class="nf-btn" onclick={() => { trying = true; }} data-model-try>Try on Yesterday</button>
{/if}

{#if opened}
  <TryEvent {opened} onclose={() => { opened = null; }} />
{/if}

<style>
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-3) var(--sw-6);
    margin-bottom: var(--sw-5);
    font-weight: var(--sw-weight-medium);
    color: var(--sw-text);
  }

  select {
    min-width: 0;
    max-width: 100%;
  }

  @media (max-width: 699px), (pointer: coarse) {
    select {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
