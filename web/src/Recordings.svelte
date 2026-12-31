<script lang="ts">
  import { onMount, tick } from 'svelte';
  import type { Info, Health, Profile, Range } from './lib/sw/api';
  import { ArchiveClient } from './lib/sw/archive';
  import { allPages, describe } from './lib/sw/control';
  import type { Control } from './lib/sw/control';
  import type { PlaybackStatus } from './lib/sw/playback';

  let { client, camera, name, health }: { client: Control; camera: string; name: string; health?: Health } = $props();
  let canvas = $state<HTMLCanvasElement>();
  let archive: ArchiveClient | undefined;
  let info: Info | undefined;
  let disposed = false;
  let request = 0;
  let coverage = $state<Range[]>([]);
  let status = $state<PlaybackStatus | null>(null);
  let profile: Profile = $state('sub');
  let message = $state('');
  let waiting = $state(false);
  let start = $state('');
  let end = $state('');
  let scrub = $state(0);
  let scrubbing = $state(false);
  let rate = $state(4);
  let range = $state<Range | null>(null);
  let activeProfile = $state<Profile>('sub');
  const position = $derived(scrubbing ? scrub : status?.displayed?.ptsUs ?? (range?.start_us ?? 0));

  const stamp = (us: number) => new Date(us / 1000).toISOString().replace('T', ' ').replace('.000Z', 'Z');
  const inputTime = (us: number) => new Date(us / 1000).toISOString().slice(0, 19);

  onMount(() => {
    const timer = setInterval(() => { if (archive) status = archive.status; }, 100);
    void (async () => {
      const result = await client.info();
      if (disposed) return;
      if (!result.ok) { message = describe(result); return; }
      info = result.value;
      start = inputTime(info.now_us - 3_600_000_000);
      end = inputTime(info.now_us + 1_000_000);
      await load();
    })();
    return () => {
      disposed = true;
      clearInterval(timer);
      archive?.close();
    };
  });

  async function load(event?: SubmitEvent) {
    event?.preventDefault();
    if (!info) return;
    const generation = ++request;
    const startUs = Date.parse(start + 'Z') * 1000;
    const endUs = Date.parse(end + 'Z') * 1000;
    if (!Number.isSafeInteger(startUs) || !Number.isSafeInteger(endUs) || startUs >= endUs) {
      message = 'Choose an end time later than the start time.';
      return;
    }
    waiting = true;
    archive?.close();
    archive = undefined;
    status = null;
    coverage = [];
    range = null;
    message = '';
    activeProfile = profile;
    const cut = { start_us: startUs, end_us: endUs };
    try {
      const result = await allPages((page) => client.coverage(camera, { ...cut, stream: activeProfile }, page));
      if (disposed || generation !== request) return;
      if (!result.ok) { message = describe(result); return; }
      coverage = result.value;
      if (!coverage.length) { message = 'No recordings in this interval.'; return; }
      range = { start_us: coverage[0].start_us, end_us: coverage.at(-1)!.end_us };
      await tick();
      if (disposed || generation !== request || !canvas) return;
      archive = new ArchiveClient(client, info, camera, activeProfile, range, canvas,
        health?.streams[activeProfile].probe.fps ?? undefined, coverage);
      archive.seek(range.start_us);
      status = archive.status;
    } catch (error) {
      message = error instanceof Error ? error.message : 'The archive view could not start.';
    } finally {
      if (!disposed && generation === request) waiting = false;
    }
  }

  function preview(value: number) {
    scrubbing = true;
    scrub = value;
    archive?.scrub(value);
  }

  function finish(value: number) {
    scrubbing = false;
    archive?.seek(value);
  }
</script>

<h2>Recordings for {name}</h2>
<form onsubmit={load}>
  <label>Profile <select bind:value={profile}><option value="main">Main</option><option value="sub">Sub</option></select></label>
  <label>From (UTC) <input type="datetime-local" step="1" bind:value={start} required /></label>
  <label>To (UTC) <input type="datetime-local" step="1" bind:value={end} required /></label>
  <button disabled={waiting}>Load coverage</button>
</form>
{#if message}<p role="alert">{message}</p>{/if}
{#if range}
  <canvas bind:this={canvas} width="640" height="360" aria-label="Recorded video"></canvas>
  <h3>Coverage</h3>
  <ul>{#each coverage as interval}<li>{stamp(interval.start_us)} to {stamp(interval.end_us)}</li>{/each}</ul>
  <label>Timeline
    <input type="range" min={range.start_us} max={range.end_us - 1} step="1" value={position}
      oninput={(event) => preview(event.currentTarget.valueAsNumber)}
      onchange={(event) => finish(event.currentTarget.valueAsNumber)} />
  </label>
  <p>
    <button onclick={() => archive?.play(rate)}>Play</button>
    <button onclick={() => archive?.shortPause()}>Hold</button>
    <button onclick={() => archive?.pause()}>Pause</button>
    <button onclick={() => archive?.step('backward')} disabled={!status?.displayed}>Step backward</button>
    <button onclick={() => archive?.step('forward')} disabled={!status?.displayed}>Step forward</button>
    <label>Speed
      <select bind:value={rate} onchange={() => archive?.play(rate)}>
        {#each [1, 2, 4, 8, 16, 32, 64] as value}<option value={value}>{value / 4}×</option>{/each}
      </select>
    </label>
  </p>
  {#if status}
    <p data-testid="archive" data-status={JSON.stringify(status)}>
      {status.phase} · {status.displayed ? stamp(status.displayed.ptsUs) : 'Waiting for a picture'}
      · achieved {status.achieved.toFixed(2)}× · preroll remaining {status.preroll}
      {#if status.target} · {status.target.precision}{/if}
    </p>
    {#each status.gaps as gap}<p>Gap from {stamp(gap.start_us)} to {stamp(gap.end_us)}.</p>{/each}
    {#if status.error}<p role="status">{status.error}</p>{/if}
  {/if}
{/if}

<style>
  canvas { display: block; width: min(100%, 640px); height: auto; aspect-ratio: 16 / 9; }
  input[type=range] { width: min(70vw, 640px); }
</style>
