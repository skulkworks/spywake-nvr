<script lang="ts">
  // The menu of the Boxes button, in the grid's top bar and over a camera's picture: each draws its own
  // button, with the same icon, and opens this with `openMenu`. The menu's entries, order and words are the Mac and iOS
  // app's (`BoxesMenu.swift`): Show boxes (also B), Classes, Picture (also W), Live picture, Show camera text and Include
  // boxes in snapshots. Every setting is kept on this device (`device-settings.ts`) and takes effect at once everywhere
  // boxes are drawn, in every tab. Not moving, Labels and Boxes on grid tiles are the server's, set for everyone in
  // Settings → Viewing: the menu says where they are. It is a `ToolPanel`.
  import { holdWords } from './boxes';
  import { analysisAvailable } from './events/filter';
  import type { PictureFit } from './grid';
  import { deviceSettings, type DeviceSettings } from './device-settings';
  import { navigate } from './router';
  import { useSession } from './session-context';
  import ToolPanel from './ToolPanel.svelte';

  let { neededUs, capUs, lineUs = null, onopenchange, trigger = 'under', fit = false, gridPictures = null, boxes }: {
    /** The hold the boxes of the view on screen need (µs), for the menu's words on the live hold; 0 before it knows. */
    neededUs: number;
    /** The most the view can hold now (µs): 0.4 s, or what its queue carries. The words state the hold within it. */
    capUs: number;
    /** What an open camera's pictures need to play evenly on a slow connection (µs), while live is held for that. */
    lineUs?: number | null;
    onopenchange?: (open: boolean) => void;
    /** Where it opens: under the control given to `openMenu`, or in the middle for a phone's ⋯. */
    trigger?: 'external' | 'under';
    /** Offer how the picture fits its space, Fill or Whole (also W): not on a phone or tablet held upright, always whole. */
    fit?: boolean;
    /** On the grid: how its tiles show their pictures, offered under Picture in place of the camera's setting. */
    gridPictures?: { readonly value: PictureFit; readonly set: (pictures: PictureFit) => void } | null;
    /** Whether this view has boxes. Unset, as on the grid, it has them where the server has detection. */
    boxes?: boolean;
  } = $props();

  let panel = $state<ReturnType<typeof ToolPanel>>();
  const settings = $derived($deviceSettings);
  const { recorder } = useSession();
  const admin = $derived($recorder?.session.role === 'admin');
  /** Without detection there are no boxes to set. */
  const analysis = $derived(boxes ?? analysisAvailable($recorder?.info));

  function openViewing(event: MouseEvent) {
    event.preventDefault();
    panel?.close(false);
    navigate('/settings/viewing');
  }
  const menuId = `boxes-menu-${Math.random().toString(36).slice(2)}`;

  export const openMenu = (from?: HTMLElement | null) => panel?.openMenu(from);
  export const isOpen = () => panel?.isOpen() ?? false;
  export const place = () => panel?.place();
  function set<K extends keyof DeviceSettings>(key: K, value: DeviceSettings[K]) {
    deviceSettings.set(key, value);
  }

  const classes = [
    { key: 'boxesPeople', label: 'People' },
    { key: 'boxesVehicles', label: 'Vehicles' },
    { key: 'boxesAnimals', label: 'Animals' },
    { key: 'boxesOther', label: 'Other' },
  ] as const;
</script>

<ToolPanel
  bind:this={panel}
  label="Boxes"
  {trigger}
  first={'input[type="checkbox"], input:checked'}
  {onopenchange}
  id={menuId}
  data-boxes-menu
>
  {#if analysis}
    <label class="row switch-row">
      <span class="title">Show boxes</span>
      <kbd>B</kbd>
      <input
        type="checkbox"
        role="switch"
        class="switch"
        checked={settings.boxes}
        onchange={(event) => set('boxes', event.currentTarget.checked)}
        data-boxes-setting="boxes"
      />
    </label>
  {/if}

  {#if analysis}
    <fieldset>
      <legend>Classes</legend>
      <div class="choices">
        {#each classes as item (item.key)}
          <label class="choice">
            <input type="checkbox" checked={settings[item.key]} onchange={(event) => set(item.key, event.currentTarget.checked)} data-boxes-setting={item.key} />
            <span>{item.label}</span>
          </label>
        {/each}
      </div>
    </fieldset>
  {/if}
  {#if fit || gridPictures}
    <fieldset>
      <legend>Picture <kbd>W</kbd></legend>
      <div class="choices">
        {#each [{ value: 'fill', label: 'Fill' }, { value: 'whole', label: 'Whole' }] as const as item (item.value)}
          <label class="choice">
            <input type="radio" name="{menuId}-fit" checked={(gridPictures?.value ?? settings.cameraFit) === item.value}
              onchange={() => (gridPictures ? gridPictures.set(item.value) : set('cameraFit', item.value))}
              data-boxes-setting={gridPictures ? 'gridFit' : 'cameraFit'} value={item.value} />
            <span>{item.label}</span>
          </label>
        {/each}
      </div>
    </fieldset>
  {/if}
  {#if analysis}
    <fieldset>
      <legend>Live picture</legend>
      <label class="option">
        <input type="radio" name="{menuId}-live" checked={settings.liveHold === 'exact'} onchange={() => set('liveHold', 'exact')} data-boxes-setting="liveHold" value="exact" />
        <span class="text">
          <span class="title">Boxes exact</span>
          <span class="hint" data-boxes-hold-words>{holdWords(neededUs, capUs, lineUs)}</span>
        </span>
      </label>
      <label class="option">
        <input type="radio" name="{menuId}-live" checked={settings.liveHold === 'soonest'} onchange={() => set('liveHold', 'soonest')} data-boxes-setting="liveHold" value="soonest" />
        <span class="text">
          <span class="title">Picture soonest</span>
          <span class="hint">Live is never held; boxes are estimated and trail moving things</span>
        </span>
      </label>
    </fieldset>
  {/if}
  <div class="switches">
    <label class="row switch-row">
      <span class="title">Show camera text</span>
      <input type="checkbox" role="switch" class="switch" checked={settings.showCameraText}
        onchange={(event) => set('showCameraText', event.currentTarget.checked)} data-boxes-setting="showCameraText" />
    </label>
    {#if analysis}
      <label class="row switch-row">
        <span class="title">Include boxes in snapshots</span>
        <input type="checkbox" role="switch" class="switch" checked={settings.snapshotBoxes}
          onchange={(event) => set('snapshotBoxes', event.currentTarget.checked)} data-boxes-setting="snapshotBoxes" />
      </label>
    {/if}
  </div>
  <p class="note">Kept on this device.</p>
  {#if analysis}
    <p class="note" data-boxes-viewing>
      {#if admin}
        Not moving, Labels and Boxes on grid tiles are set for everyone in
        <a class="sw-link" href="/settings/viewing" onclick={openViewing} data-boxes-viewing-link>Settings → Viewing</a>.
      {:else}
        Not moving, Labels and Boxes on grid tiles are set by an admin for everyone.
      {/if}
    </p>
  {/if}
</ToolPanel>

<style>
  .row,
  .option,
  .choice {
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    cursor: pointer;
  }

  .switch-row {
    min-height: var(--sw-hit-pointer);
    padding: var(--sw-2) var(--sw-5);
  }

  .switch-row .title {
    flex: 1;
    font-weight: var(--sw-weight-semibold);
  }

  kbd {
    padding: 0 5px;
    border-radius: 4px;
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-caption);
  }

  fieldset {
    margin: 0;
    padding: var(--sw-3) var(--sw-5);
    border: 0;
    border-top: 1px solid var(--sw-hairline);
  }

  .switches {
    border-top: 1px solid var(--sw-hairline);
  }

  fieldset:first-child,
  .switches:first-child {
    border-top: 0;
  }

  legend {
    float: left;
    width: 100%;
    margin-bottom: var(--sw-2);
    padding: 0;
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
  }

  .choices {
    clear: both;
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-2) var(--sw-5);
  }

  .choice {
    min-height: 28px;
    margin: 0 calc(-1 * var(--sw-2));
    padding: 0 var(--sw-2);
    gap: var(--sw-2);
  }

  .option {
    clear: both;
    align-items: flex-start;
    margin: 0 calc(-1 * var(--sw-2));
    padding: var(--sw-2);
  }

  .choice,
  .option {
    border-radius: var(--sw-r-tile);
  }

  :is(.switch-row, .choice, .option):is(:hover, :has(input:focus-visible)) {
    background: var(--sw-lift);
    box-shadow: none;
  }

  .option input {
    margin-top: 2px;
  }

  .text {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .hint {
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
  }

  /* A finger has no keys to press. */
  @media (pointer: coarse) {
    kbd { display: none; }
  }

  @media (pointer: coarse) {
    .choice,
    .option,
    .switch-row {
      min-height: var(--sw-hit-touch);
    }
  }

  input {
    accent-color: var(--sw-accent);
  }

  /* The switch: a pill that turns orange when on, as in Settings → This device. */
  .switch {
    flex: none;
    appearance: none;
    position: relative;
    width: 36px;
    height: 20px;
    margin: 0;
    border-radius: var(--sw-r-pill);
    background: var(--sw-control);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
    cursor: pointer;
    transition: background var(--sw-t-micro);
  }

  .switch::after {
    content: "";
    position: absolute;
    top: 2px;
    left: 2px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: var(--sw-text);
    transition: translate var(--sw-t-micro) var(--sw-ease-out), scale var(--sw-t-micro) var(--sw-ease-out);
  }

  .switch:checked {
    background: var(--sw-accent);
    box-shadow: none;
  }

  .switch:checked::after {
    translate: 16px;
  }

  .note {
    margin: var(--sw-2) var(--sw-5) 0;
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
  }

  .note a {
    color: var(--sw-accent);
    text-decoration: none;
  }
</style>
