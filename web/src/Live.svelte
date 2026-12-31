<script lang="ts">
  import { onMount, tick } from 'svelte';
  import type { Control } from './lib/sw/control';
  import type { Health, Profile } from './lib/sw/api';
  import { LiveClient } from './lib/sw/live';
  import type { LiveStats } from './lib/sw/live';
  import { testHook } from './test-hooks';

  let { client, cameras, initialProfile, grid, autoFallback, playoutDelayUs, measurement }: {
    client: Control;
    cameras: { id: string; name: string; health?: Health }[];
    initialProfile?: Profile;
    grid: boolean;
    autoFallback: boolean;
    playoutDelayUs?: number;
    measurement?: 'draws' | 'ticks' | 'presentation';
  } = $props();
  const canvases: HTMLCanvasElement[] = [];
  let stats = $state<LiveStats[]>([]);
  let error = $state('');
  let paused = $state<boolean[]>([]);
  let active: LiveClient | undefined;
  let pageWorkMs = $state(0);

  $effect(() => {
    cameras.forEach((camera, index) => active?.updateHealth(index, camera.health?.streams));
  });

  onMount(() => {
    let disposed = false;
    const started = performance.now();
    let domWork = 0;
    const unhook = __SW_TEST_HOOKS__ && measurement ? testHook('swMeasureLive', () => active?.measure() ?? null) : null;
    const metrics = setInterval(() => {
      if (!active) return;
      const start = performance.now();
      stats = active.stats();
      // The page's work, for the benchmark (`data-page-work-ms`), only in the test build.
      if (__SW_TEST_HOOKS__) void tick().then(() => {
        domWork += performance.now() - start;
        if (active) pageWorkMs = active.pageWorkMs + domWork;
      });
    }, 250);
    void (async () => {
      const info = await client.info();
      if (disposed) return;
      if (!info.ok) { error = 'Server information is unavailable.'; return; }
      active = new LiveClient(client, info.value, cameras.map((camera, i) => ({
        cameraId: camera.id, profile: initialProfile, health: camera.health?.streams, canvas: canvases[i], autoFallback, playoutDelayUs, measurement,
      })), started, (detail) => { if (!disposed) error = detail; });
      stats = active.stats();
    })().catch((cause: unknown) => { if (!disposed) error = cause instanceof Error ? cause.message : 'Live view failed.'; });
    return () => {
      disposed = true;
      unhook?.();
      clearInterval(metrics);
      active?.close();
    };
  });

  const ms = (value: number | null | undefined) => value == null ? '—' : value.toFixed(1);
</script>

<h2 data-page-work-ms={__SW_TEST_HOOKS__ ? pageWorkMs : undefined}>Live video</h2>
{#if error}<p role="alert">{error}</p>{/if}
<div class:grid>
{#each cameras as camera, i (camera.id)}
  {@const stream = stats[i]}
  <section data-testid="live-lane" data-stats={__SW_TEST_HOOKS__ && stream ? JSON.stringify(stream) : undefined}>
    <h3>{camera.name}</h3>
    <label>Profile
      <select onchange={(event) => active?.select(i, (event.currentTarget.value || undefined) as Profile | undefined)}>
        <option value="" selected={!initialProfile}>Automatic</option>
        <option value="main" selected={initialProfile === 'main'}>Main</option>
        <option value="sub" selected={initialProfile === 'sub'}>Sub</option>
      </select>
    </label>
    {#if !grid}
      <button onclick={() => {
        paused[i] = !paused[i];
        if (paused[i]) active?.pause(i);
        else active?.resume(i);
      }}>{paused[i] ? 'Resume view' : 'Pause view'}</button>
    {/if}
    <p>{stream?.status ?? 'Checking browser codecs'}</p>
    <canvas bind:this={canvases[i]} width="640" height="360" aria-label={camera.name}></canvas>
    {#if stream && !grid}
      <ul>
        <li>Stream {stream.profile} {stream.codec ?? ''} · {stream.width} × {stream.height}</li>
        <li>First picture {ms(stream.firstMs)} ms · after reconnect {ms(stream.reconnectMs)} ms</li>
        <li>Decoded {stream.decoded} · drawn {stream.drawn} · late {stream.late} · dropped {stream.dropped}</li>
        <li>Decode queue {stream.decodeQueue} · decoder errors {stream.decoderErrors} · pictures left out for damage {stream.decoderRepairs} · kept to go on past one {(stream.keptBytes / 1024 / 1024).toFixed(1)} MB</li>
        <li>Clock offset {ms(stream.clock && stream.clock.offsetUs / 1000)} ms · uncertainty {ms(stream.clock && stream.clock.uncertaintyUs / 1000)} ms</li>
        <li>Last draw {ms(stream.latenessUs / 1000)} ms relative to due time · playout delay {ms(stream.playoutDelayUs / 1000)} ms</li>
      </ul>
    {/if}
  </section>
{/each}
</div>

<style>
  canvas { display: block; width: min(100%, 960px); height: auto; aspect-ratio: 16 / 9; }
  .grid { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: .75rem; }
  .grid h3 { margin: 0; }
  .grid p { margin: .25rem 0; }
  @media (max-width: 800px) { .grid { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
</style>
