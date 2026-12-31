<script lang="ts">
  import SessionRoot from './ui/SessionRoot.svelte';

  // The labs are in the test build only: the shipped build has neither address nor their code.
  // The timeline track lab: remove this function, its uses below and src/ui/timeline/lab/ together.
  function isTrackLabAddress(): boolean {
    return __SW_TEST_HOOKS__ && location.pathname === '/' && location.hash.startsWith('#timeline-lab');
  }

  // The box lab: remove this function, its uses below and src/ui/boxes-lab/ together.
  function isBoxLabAddress(): boolean {
    return __SW_TEST_HOOKS__ && location.pathname === '/' && location.hash.startsWith('#boxes-lab');
  }

  function isDiagnosticsAddress(): boolean {
    return location.pathname === '/' && location.hash !== '' && !isTrackLabAddress() && !isBoxLabAddress();
  }

  let diagnostics = $state(isDiagnosticsAddress());
  let trackLab = $state(isTrackLabAddress());
  let boxLab = $state(isBoxLabAddress());

  $effect(() => {
    const sync = () => {
      diagnostics = isDiagnosticsAddress();
      trackLab = isTrackLabAddress();
      boxLab = isBoxLabAddress();
    };
    window.addEventListener('hashchange', sync);
    window.addEventListener('popstate', sync);
    return () => {
      window.removeEventListener('hashchange', sync);
      window.removeEventListener('popstate', sync);
    };
  });
</script>

{#if __SW_TEST_HOOKS__ && trackLab}
  {#await import('./ui/timeline/lab/TrackLab.svelte') then lab}
    <lab.default />
  {/await}
{:else if __SW_TEST_HOOKS__ && boxLab}
  {#await import('./ui/boxes-lab/BoxLab.svelte') then lab}
    <lab.default />
  {/await}
{:else if diagnostics}
  {#await import('./Diagnostics.svelte') then page}
    <page.default />
  {/await}
{:else}
  <SessionRoot />
{/if}
