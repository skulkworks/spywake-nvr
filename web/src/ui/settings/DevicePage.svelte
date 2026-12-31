<!--
  Settings → This device: what this browser keeps for itself, through the device-settings
  interface (`device-settings.ts`), the grid's own record (`grid-setting.ts`) and the readout's switch. Every control
  here is kept in this browser and works while the server isn't answering, so the page never shows the banner; only
  Sign Out needs the server.
  The groups, their order, the rows' names and help (`device-rows.ts`) and the defaults are the Mac and iOS app's too:
  - **Grid:** Activity on camera tiles (with analysis), Grid picture (the setting Arrange and the grid's Boxes menu
    change), Grid layout (a summary, with Reset to Fit All) and Performance figures.
  - **Camera:** Camera picture (the one a camera's Boxes menu changes) and, with analysis, Live picture (with this
    tab's own measure of how long boxes take).
  - **Boxes** (with `analysis.v1`): Show boxes, Classes, Include boxes in snapshots; the rest is Viewing's, for everyone.
  - **Camera text:** shown on the picture, and in snapshots.
  - **Keyboard:** the sheet of every key.
  - **Account:** who this browser is signed in as, and Sign Out.
  Connection's rows (Network, Cameras on the sub stream) come with the packages that build them.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import { deviceSettings, type DeviceSettings } from '../device-settings';
  import { analysisAvailable } from '../events/filter';
  import { readoutSwitch } from '../grid-readout';
  import { gridWrites, readGrid, writeLayout, writePictures } from '../grid-setting';
  import type { PictureFit } from '../grid';
  import { useSession } from '../session-context';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { openKeysSheet } from '../keys';
  import { measuredHold } from '../measured-hold';
  import { gridSummary, holdHelp } from './device-page';
  import { DEVICE_ROWS, LAYOUT_KEPT } from './device-rows';
  import type { RowLine as Line } from './lines';
  import type { SectionPageProps } from './pages';
  import { deviceHelp } from './people';
  import SectionPage from './SectionPage.svelte';
  import Segmented from './Segmented.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import './notifications.css';
  import './people.css';

  let { section, note }: SectionPageProps = $props();

  const session = useSession();
  const { recorder, catalog, people } = session;
  const info = $derived($recorder?.info ?? null);
  const analysis = $derived(analysisAvailable(info));
  const admin = $derived($recorder?.session.role === 'admin');

  function set<K extends keyof DeviceSettings>(key: K, value: DeviceSettings[K]) {
    deviceSettings.set(key, value);
  }

  // --- Grid layout: this browser's record for this server and person, read again when another tab or Reset writes it.
  let layoutRead = $state(0);
  const onStorage = (event: StorageEvent) => {
    if (event.key === null || event.key.startsWith('sw.grid.')) layoutRead++;
  };
  window.addEventListener('storage', onStorage);
  onDestroy(() => window.removeEventListener('storage', onStorage));
  const grid = $derived.by(() => {
    void layoutRead;
    void $gridWrites;
    const value = $recorder;
    return value ? readGrid(() => localStorage, value.info.id, value.session.user_id) : null;
  });
  const names = $derived(new Map(($catalog ?? []).map((camera) => [camera.id, camera.name])));
  function resetGrid() {
    const value = $recorder;
    if (!value || !grid?.layout) return;
    writeLayout(() => localStorage, value.info.id, value.session.user_id, null);
    layoutRead++;
  }

  function setGridPictures(pictures: PictureFit) {
    const value = $recorder;
    if (value) writePictures(() => localStorage, value.info.id, value.session.user_id, pictures);
  }
  const FITS = [{ value: 'fill', label: 'Fill' }, { value: 'whole', label: 'Whole' }] as const;

  const classes = [
    { key: 'boxesPeople', label: 'People' },
    { key: 'boxesVehicles', label: 'Vehicles' },
    { key: 'boxesAnimals', label: 'Animals' },
    { key: 'boxesOther', label: 'Other' },
  ] as const;

  // --- Account ---------------------------------------------------------------------------------------------------
  const me = $derived($recorder ? ($people?.users.get($recorder.session.user_id)?.value.name ?? null) : null);
  const thisDevice = $derived($recorder ? ($people?.devices.get($recorder.session.principal_id) ?? null) : null);
  let asking = $state(false);
  let signingOut = $state(false);
  let signOutLine = $state.raw<Line | null>(null);
  async function signOut() {
    if (signingOut) return;
    signingOut = true;
    const done = await session.signOut();
    signingOut = false;
    asking = false;
    signOutLine = done ? null : { tone: 'bad', text: 'Couldn’t reach the server, so this browser is still signed in. Try again once it answers.' };
  }
</script>

{#snippet toggle(row: keyof typeof DEVICE_ROWS, key: 'tileActivity' | 'boxes' | 'snapshotBoxes' | 'showCameraText' | 'snapshotCameraText')}
  <!-- The switch is described by its row's help, as ThisDevice's was; a hidden copy, as the row's help has no id. -->
  <SettingsRow id={row} {...DEVICE_ROWS[row]}>
    {#snippet control()}
      <label class="nf-switch-hit">
        <input type="checkbox" role="switch" class="nf-switch" aria-label={DEVICE_ROWS[row].title} aria-describedby="device-{key}-help" data-setting={key}
          checked={$deviceSettings[key]} onchange={(event) => set(key, event.currentTarget.checked)} />
      </label>
      <span id="device-{key}-help" hidden>{DEVICE_ROWS[row].help}</span>
    {/snippet}
  </SettingsRow>
{/snippet}

<SectionPage {section}>
  <div class="device">
  {#if note}<p class="note" role="status" data-access-line>{note}</p>{/if}

  <SettingsGroup title="Grid" name="grid">
    {#if analysis}{@render toggle('tile-activity', 'tileActivity')}{/if}
    <SettingsRow id="grid-picture" {...DEVICE_ROWS['grid-picture']}>
      {#snippet control()}
        <span id="device-grid-picture" hidden>{DEVICE_ROWS['grid-picture'].title}</span>
        <Segmented name="device-grid-picture" labelledby="device-grid-picture" options={FITS} value={grid?.pictures ?? null}
          onchange={setGridPictures} data-setting="gridPictures" />
      {/snippet}
    </SettingsRow>
    <SettingsRow id="grid-layout" title={DEVICE_ROWS['grid-layout'].title} help="{LAYOUT_KEPT}: {gridSummary(grid?.layout ?? null, names)}">
      {#snippet control()}
        <button type="button" class="nf-btn nf-small" data-grid-reset disabled={!grid?.layout} onclick={resetGrid}>Reset to Fit All</button>
      {/snippet}
    </SettingsRow>
    <SettingsRow id="readout" {...DEVICE_ROWS.readout}>
      {#snippet control()}
        <label class="nf-switch-hit">
          <input type="checkbox" role="switch" class="nf-switch" aria-label={DEVICE_ROWS.readout.title} aria-describedby="device-readout-help" data-setting="readout"
            checked={$readoutSwitch} onchange={(event) => readoutSwitch.set(event.currentTarget.checked)} />
        </label>
        <span id="device-readout-help" hidden>{DEVICE_ROWS.readout.help}</span>
      {/snippet}
    </SettingsRow>
  </SettingsGroup>

  <SettingsGroup title="Camera" name="camera">
    <SettingsRow id="camera-picture" {...DEVICE_ROWS['camera-picture']}>
      {#snippet control()}
        <span id="device-camera-picture" hidden>{DEVICE_ROWS['camera-picture'].title}</span>
        <Segmented name="device-camera-picture" labelledby="device-camera-picture" options={FITS} value={$deviceSettings.cameraFit}
          onchange={(fit) => set('cameraFit', fit)} data-setting="cameraFit" />
      {/snippet}
    </SettingsRow>
    {#if analysis}
      <SettingsRow id="live-picture" title={DEVICE_ROWS['live-picture'].title} help={holdHelp($measuredHold)} stack>
        {#snippet control()}
          <span class="nf-seg" role="radiogroup" aria-label={DEVICE_ROWS['live-picture'].title}>
            <label class="nf-seg-option"><input type="radio" name="device-live-hold" value="exact" data-setting="liveHold"
              checked={$deviceSettings.liveHold === 'exact'} onchange={() => set('liveHold', 'exact')} />Boxes exact</label>
            <label class="nf-seg-option"><input type="radio" name="device-live-hold" value="soonest" data-setting="liveHold"
              checked={$deviceSettings.liveHold === 'soonest'} onchange={() => set('liveHold', 'soonest')} />Picture soonest</label>
          </span>
        {/snippet}
      </SettingsRow>
    {/if}
  </SettingsGroup>

  {#if analysis}
    <SettingsGroup title="Boxes" name="boxes">
      {@render toggle('show-boxes', 'boxes')}
      <SettingsRow id="box-classes" {...DEVICE_ROWS['box-classes']} stack>
        {#snippet control()}
          <span class="chips" role="group" aria-label="Classes boxes are drawn for">
            {#each classes as each (each.key)}
              <button type="button" class="nf-chip" aria-pressed={$deviceSettings[each.key]} data-setting={each.key}
                onclick={() => set(each.key, !$deviceSettings[each.key])}>{each.label}</button>
            {/each}
          </span>
        {/snippet}
      </SettingsRow>
      {@render toggle('snapshot-boxes', 'snapshotBoxes')}
    </SettingsGroup>
    <p class="foot" data-boxes-rest>
      {#if !admin}
        Not moving, Labels and Boxes on grid tiles are set by an admin for everyone.
      {:else}
        Not moving, Labels and Boxes on grid tiles are set for everyone in <a class="nf-link" href="/settings/viewing" data-viewing-link>Settings → Viewing</a>.
      {/if}
    </p>
  {/if}

  <SettingsGroup title="Camera text" name="camera-text">
    {@render toggle('show-camera-text', 'showCameraText')}
    {@render toggle('snapshot-camera-text', 'snapshotCameraText')}
  </SettingsGroup>

  <SettingsGroup title="Keyboard" name="keyboard">
    <SettingsRow id="keyboard-shortcuts" {...DEVICE_ROWS['keyboard-shortcuts']}>
      {#snippet control()}
        <button type="button" class="nf-btn nf-small" aria-label="Show keyboard shortcuts" data-keys-show
          onclick={(event) => openKeysSheet(event.currentTarget)}>Show</button>
      {/snippet}
    </SettingsRow>
  </SettingsGroup>

  <!-- A visit to a demo has no account: Leave Demo is at the bottom of every screen. -->
  {#if !info?.demo}
    <SettingsGroup title="Account" name="account">
      <SettingsRow id="sign-out" title={me ? `Signed in as ${me}` : 'Signed in'}
        help={thisDevice ? `This browser is “${thisDevice.value.name}”: ${deviceHelp(thisDevice.value, null, session.serverNowUs(), info?.timezone)}.` : undefined}
        line={signOutLine}>
        {#snippet badge()}
          {#if $recorder}<span class="pp-tag" class:accent={admin} data-role={$recorder.session.role}>{admin ? 'Admin' : 'Viewer'}</span>{/if}
        {/snippet}
        {#snippet control()}
          <button type="button" class="nf-btn nf-small" data-sign-out-here onclick={() => { signOutLine = null; asking = true; }}>Sign Out</button>
        {/snippet}
      </SettingsRow>
    </SettingsGroup>
  {/if}
  </div>
</SectionPage>

{#if asking}
  <ConfirmSheet name="sign-out-here" title="Sign out of this browser?" confirm="Sign Out" busy={signingOut} onconfirm={signOut} oncancel={() => { asking = false; }}>
    <p>This browser can’t use this server again until it signs in with a new code. What it keeps on this page stays.</p>
  </ConfirmSheet>
{/if}

<style>
  .note {
    margin: var(--sw-5) 0 0;
    padding: 10px 14px;
    border-radius: 10px;
    background: rgba(217, 164, 65, 0.1);
    box-shadow: inset 0 0 0 1px rgba(217, 164, 65, 0.35);
    font-size: var(--sw-size-small);
    color: var(--sw-text);
  }

  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-3);
  }

  .foot {
    margin: var(--sw-3) var(--sw-2) 0;
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  :global([data-settings-row]) .pp-tag {
    margin-left: 8px;
    vertical-align: 1px;
  }

  /* In the middle of a sentence: a line's height, not a button's, wherever notifications.css makes it one. */
  @media (max-width: 699px), (pointer: coarse) {
    .foot .nf-link {
      display: inline;
    }
  }

  @media (pointer: coarse) {
    .nf-btn,
    .nf-chip {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
