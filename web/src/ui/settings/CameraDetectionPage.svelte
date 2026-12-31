<!--
  A camera's Advanced detection, at /settings/cameras/{id}/detection, with "‹ <camera>" back
  to the camera's page: the rows of `CameraAnalysis` in its advanced form, in a scope of their own that ends when the
  page goes.
-->
<script lang="ts">
  import { useSession } from '../session-context';
  import CameraAnalysis from './CameraAnalysis.svelte';
  import { useSettings } from './context';
  import LookAgain from './LookAgain.svelte';
  import { usePage } from './scope';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';

  let { section, cameraId }: { section: Section; cameraId: string } = $props();

  const settings = useSettings();
  const { catalog } = useSession();
  const camera = $derived($catalog?.find((each) => each.id === cameraId) ?? null);
  const page = usePage();
</script>

<SectionPage {section} title="Advanced detection" description={camera ? `How the server looks at ${camera.name}’s picture.` : null}
  back={{ href: camera ? `/settings/cameras/${cameraId}` : '/settings/cameras', label: camera?.name ?? 'Cameras' }}>
  {#if !$catalog}
    <p class="quiet">Loading…</p>
  {:else if !camera}
    <p class="quiet" data-camera-missing>This camera isn’t on this server. <a href="/settings/cameras">Go to the camera list</a>.</p>
  {:else}
    <div data-camera-detection={cameraId}>
      <CameraAnalysis {cameraId} advanced context={page.current().context(settings.engine)} canWrite={settings.canWrite} />
      <LookAgain {cameraId} canWrite={settings.canWrite} />
    </div>
  {/if}
</SectionPage>

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .quiet a {
    color: var(--sw-accent);
  }
</style>
