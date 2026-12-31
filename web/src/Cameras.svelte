<script lang="ts">
  import { untrack } from 'svelte';
  import Discovery from './Discovery.svelte';
  import Live from './Live.svelte';
  import Recordings from './Recordings.svelte';
  import type { Control } from './lib/sw/control';
  import { mirrorStores } from './lib/sw/stores';

  let { client, admin, signedOut }: { client: Control; admin: boolean; signedOut: () => void } = $props();
  const { state: mirrorState, catalog, health, start, stop } = untrack(() => mirrorStores(client, () => signedOut()));
  // The mirror only tries again when its socket goes: that the sign-in has ended is for the page to find out.
  const lost = $derived($mirrorState.phase === 'retrying');
  $effect(() => {
    if (lost) void client.session().then((result) => { if (!result.ok && result.kind === 'api' && result.status === 401) signedOut(); });
  });
  $effect(() => { start(); return stop; });
  let route = $state(location.hash.slice(1));
  const [screen, options = ''] = $derived(route.split('?'));
  const params = $derived(new URLSearchParams(options));
  const grid = $derived(screen === 'live-all' || screen === 'live-grid');
  const count = $derived(Math.max(1, Math.min(32, Number(params.get('count')) || 12)));
  const delay = $derived(params.has('delay') ? Number(params.get('delay')) : undefined);
  // The benchmark's measurement switch (`?measure=`), only in the test build.
  const measurement = $derived(__SW_TEST_HOOKS__ ? params.get('measure') : null);
  const selected = $derived($catalog.find((item) => route === 'live/' + item.id && !item.resource.data.retired));
  const recorded = $derived($catalog.find((item) => route === 'recordings/' + item.id));
  const enabled = $derived($catalog.filter(({ resource }) => resource.data.enabled && !resource.data.retired));
  const tiles = $derived((grid ? enabled.toSorted((a, b) =>
    a.resource.data.name.localeCompare(b.resource.data.name, undefined, { numeric: true })).slice(0, count) : selected ? [selected] : [])
    .map((item) => ({ id: item.id, name: item.resource.data.name, health: healthById.get(item.id) })));
  const healthById = $derived(new Map($health.map((item) => [item.id, item.resource.data])));
</script>

<svelte:window onhashchange={() => { route = location.hash.slice(1); }} />

<h2>Cameras</h2>
<p data-testid="mirror" data-phase={$mirrorState.phase} data-resets={$mirrorState.resets}>Mirror {$mirrorState.phase}{#if $mirrorState.detail} · {$mirrorState.detail}{/if}</p>
{#if !$catalog.length && $mirrorState.cursor}<p>No cameras available.</p>{/if}
<p><a href="#cameras">Camera list</a> · <a href="#live-grid">Live grid</a> · <a href="#live-all">Live sub streams</a>
  {#if admin} · <a href="#discovery">Add cameras</a>{/if}</p>
<ul>
  {#each $catalog as item (item.id)}
    {@const camera = item.resource.data}
    {@const streams = healthById.get(item.id)?.streams}
    <li>
      {camera.name}
      {#if camera.retired}
        · retired
      {:else if streams}
        · main {streams.main.state} · sub {streams.sub.state}
      {:else}
        · {camera.enabled ? 'waiting for health' : 'disabled'}
      {/if}
      {#if !camera.retired} · <a href={'#live/' + item.id}>Live</a>{/if}
      · <a href={'#recordings/' + item.id}>Recordings</a>
    </li>
  {/each}
</ul>

{#if admin && screen === 'discovery'}<Discovery {client} />{/if}

{#if tiles.length}
  {#key route + tiles.map(({ id }) => id).join(',')}
    <Live {client} cameras={tiles} {grid} initialProfile={screen === 'live-all' ? 'sub' : params.get('profile') === 'main' ? 'main' : undefined}
      autoFallback={params.get('fallback') !== 'off'} playoutDelayUs={delay !== undefined && [0, 15, 30, 50, 60, 100].includes(delay) ? delay * 1000 : undefined}
      measurement={measurement === 'draws' || measurement === 'ticks' || measurement === 'presentation' ? measurement : undefined} />
  {/key}
{/if}

{#if recorded}
  {#key recorded.id}
    <Recordings {client} camera={recorded.id} name={recorded.resource.data.name} health={healthById.get(recorded.id)} />
  {/key}
{/if}
