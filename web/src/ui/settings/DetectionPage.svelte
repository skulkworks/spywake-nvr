<!--
  Settings → Detection's addresses: Detection itself at /settings/detection, and the defaults' Advanced detection at
  /settings/detection/advanced. Each is its own page, made again when the address changes, with its own scope: leaving
  one ends its sheets and pending work, and a late answer to it acts on nothing.
-->
<script lang="ts">
  import DetectionAdvanced from './DetectionAdvanced.svelte';
  import DetectionMain from './DetectionMain.svelte';
  import type { SectionPageProps } from './pages';
  import SectionPage from './SectionPage.svelte';

  let { section, rest }: SectionPageProps = $props();
  const where = $derived(rest.length === 0 ? 'main' : rest.length === 1 && rest[0] === 'advanced' ? 'advanced' : 'lost');
</script>

{#key where}
  {#if where === 'main'}
    <DetectionMain {section} />
  {:else if where === 'advanced'}
    <DetectionAdvanced {section} />
  {:else}
    <SectionPage {section} title="Nothing in Settings at this address" description={null} back={{ href: '/settings/detection', label: 'Detection' }}>
      <p class="quiet"><a href="/settings/detection">Go to Detection</a></p>
    </SectionPage>
  {/if}
{/key}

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
