<!--
  Settings → a camera → Recording, under "Microphone": the camera's own microphone volume, noise reduction and speaker
  volume, a slider for each one the camera answers with. The speaker's goes under the Speaker row (`speaker`). They are read from the camera when the page opens, and the
  rows come when it has answered; a camera that doesn't answer has none. The panel beside the speaker button over the
  camera has the same sliders (`SoundMenu.svelte`).
-->
<script lang="ts">
  import { onDestroy, type Snippet } from 'svelte';
  import { useSession } from '../session-context';
  import VolumeSlider from '../VolumeSlider.svelte';
  import { useSettings } from './context';
  import SettingsRow from './SettingsRow.svelte';
  import { CameraLevels, levelText, type LevelItem } from './sound-levels';

  let { cameraId, speaker }: { cameraId: string; /** The rows about its speaker, given the one for its volume. */ speaker?: Snippet<[Snippet]> } = $props();

  const { client } = useSession();
  const { connection } = useSettings();
  // svelte-ignore state_referenced_locally
  const id = cameraId;
  const page = new AbortController();
  onDestroy(() => page.abort());

  let items = $state.raw<readonly LevelItem[]>([]);
  // A change let go just before the page is left still goes out.
  void new CameraLevels({ read: () => client.soundLevels(id, page.signal), send: (change) => client.putSoundLevel(id, change), show: (next) => { items = next; } }).load();
</script>

{#snippet slider({ row, view, on }: LevelItem)}
  <SettingsRow id="camera-sound-{row.key}" stack title={row.title} help={row.help} line={view.line}>
    {#snippet control()}
      <VolumeSlider row label={row.title} value={view.value / 100} disabled={$connection.down} {...on} />
      <span class="value" data-level-value>{levelText(row.key, view.value)}</span>
    {/snippet}
  </SettingsRow>
{/snippet}
{#snippet volume()}{#each items.filter(({ row }) => row.key === 'speaker') as item (item.row.key)}{@render slider(item)}{/each}{/snippet}

{#each items.filter(({ row }) => row.key !== 'speaker') as item (item.row.key)}{@render slider(item)}{/each}
{#if speaker}{@render speaker(volume)}{:else}{@render volume()}{/if}

<style>
  .value {
    flex: none;
    width: 3ch;
    font-variant-numeric: tabular-nums;
    text-align: right;
    color: var(--sw-text-2);
  }
</style>
