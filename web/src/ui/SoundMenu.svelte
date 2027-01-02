<!--
  What the arrow beside a camera's speaker button opens (CameraTools): how loud this device plays it, then the camera's
  own microphone volume, noise reduction and speaker volume, for an admin and as the camera answers for them. The words
  and rules are the apps' too (`sound-levels.ts`, `SoundLevels.swift`). A phone or a tablet has buttons of its own for how
  loud it plays, so there it is the camera's alone, and there is an arrow only once the camera has answered with one.
  Over a recording there is this device's volume alone: the camera's own settings are for what it hears now.
-->
<script lang="ts">
  import { deviceSettings } from './device-settings';
  import { useSession } from './session-context';
  import RowLine from './settings/RowLine.svelte';
  import {
    CameraLevels, hasArrow, LEVELS_ARROW, LEVELS_ASKING, LEVELS_HEADING, levelText, OWN_VOLUME, panelRows, SOUND_LEVELS_CAPABILITY, type LevelItem,
  } from './settings/sound-levels';
  import ToolPanel from './ToolPanel.svelte';
  import VolumeSlider from './VolumeSlider.svelte';

  let { cameraId, on, live, ownVolume, offered = $bindable(false), onopenchange }: {
    cameraId: string;
    /** The camera is being heard. */
    on: boolean;
    /** Live is on the screen, not a recording. */
    live: boolean;
    /** This device's own volume is set here: anywhere but on a phone or a tablet. */
    ownVolume: boolean;
    /** The arrow is there to open it. */
    offered?: boolean;
    onopenchange?: (open: boolean) => void;
  } = $props();

  const { client, recorder } = useSession();
  const admin = $derived($recorder?.session.role === 'admin');
  const capability = $derived($recorder?.info.capabilities.includes(SOUND_LEVELS_CAPABILITY) ?? false);
  const camerasOwn = $derived(admin && capability && live);
  let panel = $state<ReturnType<typeof ToolPanel>>();
  let items = $state.raw<readonly LevelItem[]>([]);
  let asking = $state(false);
  let load: () => Promise<void> = async () => {};

  $effect(() => {
    const id = cameraId;
    if (!camerasOwn) return;
    const here = new AbortController();
    // A change let go just before the camera is left still goes out.
    const levels = new CameraLevels({
      read: () => client.soundLevels(id, here.signal), send: (change) => client.putSoundLevel(id, change),
      show: (next) => { if (!here.signal.aborted) items = next; },
    });
    load = async () => {
      asking = true;
      await levels.load();
      if (!here.signal.aborted) asking = false;
    };
    return () => {
      here.abort();
      panel?.close(false);
      items = [];
      asking = false;
      load = async () => {};
    };
  });

  const rows = $derived(panelRows({ ownVolume, admin, capability, live, levels: Object.fromEntries(items.map(({ row, view }) => [row.key, view.value])) }));
  $effect(() => { offered = hasArrow(rows, { on, open: panel?.isOpen() ?? false }); });
  // Without a volume of its own the arrow waits for the camera's answer.
  $effect(() => { if (on && !ownVolume && camerasOwn) void load(); });

  export function openMenu(from: HTMLElement) {
    if (panel?.isOpen()) return;
    panel?.openMenu(from);
    void load();
  }
  export const isOpen = () => panel?.isOpen() ?? false;
  export const place = () => panel?.place();
</script>

<ToolPanel bind:this={panel} label={LEVELS_ARROW} {onopenchange} data-sound-menu>
  {#if rows.includes('volume')}
    <div class="level" data-sound-level="volume">
      <span class="title">{OWN_VOLUME}</span><span class="value">{Math.round($deviceSettings.soundVolume * 100)}</span>
      <VolumeSlider row label={OWN_VOLUME} value={$deviceSettings.soundVolume} onslide={(volume) => deviceSettings.set('soundVolume', volume)} />
    </div>
  {/if}
  {#if items.length > 0}
    <div class="camera" role="group" aria-label={LEVELS_HEADING}>
      <p class="heading">{LEVELS_HEADING}</p>
      {#each items as { row, view, on: slide } (row.key)}
        <div class="level" data-sound-level={row.key}>
          <span class="title">{row.title}</span><span class="value">{levelText(row.key, view.value)}</span>
          <VolumeSlider row label={row.title} value={view.value / 100} {...slide} />
          {#if row.key === 'noise_reduction'}<p class="help">{row.help}</p>{/if}
          {#if view.line}<div class="line"><RowLine line={view.line} /></div>{/if}
        </div>
      {/each}
    </div>
  {:else if asking}
    <p class="asking" data-sound-asking>{LEVELS_ASKING}</p>
  {/if}
</ToolPanel>

<style>
  .level {
    display: grid;
    grid-template-columns: 1fr auto;
    align-items: baseline;
    padding: var(--sw-2) var(--sw-5);
  }

  .level :global(input) {
    grid-column: 1 / -1;
    width: 100%;
  }

  .title {
    font-weight: var(--sw-weight-semibold);
  }

  .value {
    color: var(--sw-text-2);
    font-variant-numeric: tabular-nums;
  }

  .camera:not(:first-child),
  .asking {
    margin-top: var(--sw-3);
    border-top: 1px solid var(--sw-hairline);
  }

  .heading,
  .asking,
  .help {
    margin: 0;
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
  }

  .heading,
  .asking {
    padding: var(--sw-3) var(--sw-5) var(--sw-2);
  }

  .heading {
    font-weight: var(--sw-weight-semibold);
  }

  .help,
  .line {
    grid-column: 1 / -1;
  }
</style>
