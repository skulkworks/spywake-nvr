<!--
  A camera's Recording group, in its slot on the camera's page: Settings from,
  Record, Before and After an event, Keep footage, Use at most, Save to and Main and sub stream separately, each with
  its source; Copy to Other Cameras… on the right of the group's title.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import { useSession } from '../session-context';
  import { useSettings } from './context';
  import { SOUND_CAPABILITY } from '../camera-sound';
  import { TALK_CAPABILITY } from '../talk';
  import CameraSoundLevels from './CameraSoundLevels.svelte';
  import CameraSoundRows from './CameraSoundRows.svelte';
  import CameraSpeakerRows from './CameraSpeakerRows.svelte';
  import CopySheet from './CopySheet.svelte';
  import { timedStillsStatusNowMs } from './recording';
  import { policyWriter, recordingContext } from './recording-page';
  import RecordingRows from './RecordingRows.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import { SOUND_LEVELS_CAPABILITY } from './sound-levels';

  let { cameraId }: { cameraId: string } = $props();

  const session = useSession();
  const { recorder } = session;
  const settings = useSettings();
  const { connection } = settings;
  // svelte-ignore state_referenced_locally
  const id = cameraId;
  const context = recordingContext();
  const { mirror, status, connected } = context;
  const writer = policyWriter(context, { kind: 'camera', id });
  const scope = context.scope();
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const timedStills = $derived($recorder?.info.capabilities.includes('stills.timed') ?? false);
  const timedStillsStatus = $derived($status?.timed_stills?.find((each) => each.camera_id === id));
  const serverNowMs = $derived(timedStillsStatusNowMs($status, session.serverNowUs()));
  const soundContext = context.scope().context(settings.engine);
  let copying = $state(false);
  let copied = $state<string | null>(null);
</script>

{#snippet speaker(volume?: Snippet)}
  {#if $recorder?.info.capabilities.includes(TALK_CAPABILITY)}<CameraSpeakerRows cameraId={id} context={soundContext} {volume} />{:else}{@render volume?.()}{/if}
{/snippet}

<SettingsGroup title="Recording" name="recording"
  footnote="Changing Save to restarts that stream’s recording, which leaves a short gap in its footage. Record and the times change without one.">
  {#snippet action()}
    <button type="button" class="link sw-link" disabled={$connection.down} onclick={() => { copied = null; copying = true; }} data-copy-open>Copy to Other Cameras…</button>
  {/snippet}
  {#if copied}<p class="copied" role="status" data-copy-done>{copied}</p>{/if}
  <RecordingRows target={{ kind: 'camera', id }} {writer} {scope} mirror={$mirror} connected={$connected} streamsHref={`/settings/cameras/${id}/streams`}
    {timeZone} {timedStills} {timedStillsStatus} {serverNowMs} />
  {#if $recorder?.info.capabilities.includes(SOUND_CAPABILITY)}<CameraSoundRows cameraId={id} context={soundContext} />{/if}
  {#if $recorder?.info.capabilities.includes(SOUND_LEVELS_CAPABILITY)}<CameraSoundLevels cameraId={id} {speaker} />{:else}{@render speaker()}{/if}
</SettingsGroup>

{#if copying}
  <CopySheet sourceId={id} mirror={$mirror} parent={scope} {timeZone}
    onclose={() => { copying = false; }} ondone={(words) => { copying = false; copied = words; }} onreport={(line) => { copied = line.text; }} />
{/if}

<style>
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    cursor: pointer;
  }

  .link:disabled {
    opacity: 0.5;
    cursor: default;
  }

  @media (max-width: 699px), (pointer: coarse) {
    .link {
      min-height: var(--sw-hit-touch);
    }
  }

  .copied {
    margin: 0;
    padding: 10px var(--sw-6);
    border-bottom: 1px solid var(--sw-hairline);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }
</style>
