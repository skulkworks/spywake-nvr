<!--
  A camera's Main and sub stream separately, at /settings/cameras/{id}/streams, with
  "‹ <camera>" back to its page.
-->
<script lang="ts">
  import { useSession } from '../session-context';
  import type { Section } from './sections';
  import StreamsPage from './StreamsPage.svelte';

  let { section, cameraId }: { section: Section; cameraId: string } = $props();
  const { catalog } = useSession();
  const name = $derived($catalog?.find((camera) => camera.id === cameraId)?.name ?? 'Camera');
</script>

<StreamsPage {section} target={{ kind: 'camera', id: cameraId }} back={{ href: `/settings/cameras/${cameraId}`, label: name }}
  description={`How ${name} records each stream. Anything not set here comes from its preset or the defaults.`} />
