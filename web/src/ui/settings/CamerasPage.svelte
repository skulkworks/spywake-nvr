<!--
  Settings → Cameras: the camera list, with Add Cameras… in the page's header, at
  /settings/cameras; a camera's page at /settings/cameras/{id}, and its Advanced detection at /settings/cameras/{id}/detection.
-->
<script lang="ts">
  import SettingsCameras from '../SettingsCameras.svelte';
  import AddCamerasSheet from './AddCamerasSheet.svelte';
  import CameraDetectionPage from './CameraDetectionPage.svelte';
  import CameraSettings from './CameraSettings.svelte';
  import CameraStreams from './CameraStreams.svelte';
  import { useSettings } from './context';
  import type { SectionPageProps } from './pages';
  import SectionPage from './SectionPage.svelte';
  import SettingsPage from './SettingsPage.svelte';

  let { section, rest }: SectionPageProps = $props();
  const settings = useSettings();
  const { connection, phone } = settings;
  let adding = $state(false);
</script>

{#snippet addAction()}
  <button type="button" class="add" disabled={$connection.down} onclick={() => { adding = true; }}
    data-settings-row="add" data-add-cameras>Add Cameras…</button>
{/snippet}

{#if rest.length === 0}
  <!-- The list's own lead line says what the description would. -->
  <SectionPage {section} description={null} actions={addAction}>
    <SettingsCameras framed />
    <!-- Search's Camera video lands here: the group is on each camera's own page. -->
    <p class="where" data-settings-row="camera-video">
      <b>Camera video</b> is on each camera’s own page: open a camera to see what its streams are and to change them on the camera.
    </p>
  </SectionPage>
{:else if rest.length === 1}
  {#key rest[0]}
    <CameraSettings {section} cameraId={rest[0]} />
  {/key}
{:else if rest.length === 2 && rest[1] === 'streams'}
  <!-- A camera's Main and sub stream separately. -->
  {#key rest[0]}
    <CameraStreams {section} cameraId={rest[0]} />
  {/key}
{:else if rest.length === 2 && rest[1] === 'detection'}
  {#key rest[0]}
    <CameraDetectionPage {section} cameraId={rest[0]} />
  {/key}
{:else}
  <SettingsPage section="unknown" title="Nothing in Settings at this address" back={$phone ? { href: '/settings/cameras', label: 'Cameras' } : null} offline={null} onretry={() => {}}>
    <p class="lost"><a href="/settings/cameras">Go to Cameras</a></p>
  </SettingsPage>
{/if}

{#if adding}
  <AddCamerasSheet onclose={() => { adding = false; }} />
{/if}

<style>
  .add {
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

  .add:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .where {
    margin: var(--sw-5) var(--sw-2) 0;
    padding: var(--sw-2) 0;
    border-radius: var(--sw-r-control);
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-3);
  }

  .where b {
    font-weight: var(--sw-weight-medium);
    color: var(--sw-text-2);
  }

  .lost {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
  }

  .lost a {
    color: var(--sw-accent);
  }

  @media (pointer: coarse) {
    .add {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
