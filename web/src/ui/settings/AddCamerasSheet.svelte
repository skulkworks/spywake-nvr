<!--
  Add Cameras…: the existing discovery flow (`Discovery.svelte`, the diagnostics page's) in a
  Settings sheet, its rows linking an added camera to its page. While the server isn't answering, the sheet says so and its body is out of reach; Done still closes it.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import { derived, get } from 'svelte/store';
  import Discovery from '../../Discovery.svelte';
  import { addingLine, RECORDED_SOUND_CAPABILITY } from '../recorded-sound';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { useSettings } from './context';
  import SheetOffline from './SheetOffline.svelte';

  let { onclose }: { onclose: () => void } = $props();

  const session = useSession();
  const { connection } = useSettings();
  const { recorder } = session;
  // A search of the network doesn't say whether a camera has a microphone.
  const sound = $derived(addingLine($recorder?.info.capabilities.includes(RECORDED_SOUND_CAPABILITY) ?? false));

  // Discovery's poll reads only while the connection is up and access isn't being checked, and
  // knows how many outages there have been, so a read answered across one is no answer.
  const eligible = derived([connection, session.access], ([now, access]) => !now.down && access === 'current');
  let outages = 0;
  let was = true;
  const counting = eligible.subscribe((now) => {
    if (was && !now) outages++;
    was = now;
  });
  const waiting = new Set<() => void>();
  function ready(): Promise<void> {
    return new Promise((done) => {
      let stop: (() => void) | null = null;
      let settled = false;
      const finish = () => {
        settled = true;
        stop?.();
        if (stop) waiting.delete(stop);
        done();
      };
      stop = eligible.subscribe((ok) => { if (ok && !settled) finish(); });
      if (settled) stop();
      else waiting.add(stop);
    });
  }
  onDestroy(() => {
    counting();
    for (const stop of waiting) stop();
    waiting.clear();
  });
</script>

<SettingsDialog title="Add Cameras" name="add-cameras" {onclose}>
  {#if $connection.down}<SheetOffline />{/if}
  <p class="lead">Looks for ONVIF cameras on this server’s network. A camera added here joins the end of the list.</p>
  {#if sound}<p class="lead" data-adding-sound>{sound}</p>{/if}
  <div class="flow" inert={$connection.down} data-discovery>
    <Discovery client={session.client} gate={{ ready, eligible: () => get(eligible), outages: () => outages }}
      cameraHref={(id) => `/settings/cameras/${id}`} onopen={onclose} />
  </div>
  <div class="buttons">
    <button type="button" class="btn" data-autofocus onclick={onclose}>Done</button>
  </div>
</SettingsDialog>

<style>
  .lead {
    margin: 0 0 var(--sw-4);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .flow {
    font-size: var(--sw-size-small);
  }

  .flow :global(h2) {
    display: none;
  }

  .flow :global(button) {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    cursor: pointer;
  }

  .flow :global(button:disabled) {
    color: var(--sw-text-3);
    cursor: default;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    margin-top: var(--sw-6);
  }

  .btn {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  @media (pointer: coarse) {
    .btn,
    .flow :global(button) {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
