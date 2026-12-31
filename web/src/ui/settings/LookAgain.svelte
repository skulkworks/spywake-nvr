<!--
  Look again at kept video, a group of its own: on a camera's Advanced detection page
  for that camera, and on the Detection page for all of them, where it is there only while a look at several (or at the only camera) goes on,
  when one was made, or once after the cameras got another model (`offer`). A button opens the sheet with how far back to go
  and how long that takes; from then on the group says how it stands, with Pause, Stop and Take Away.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { Rerun, RerunDay, Reruns } from '../../lib/sw/api';
  import { modelTitle } from '../events/found-later';
  import { useSession } from '../session-context';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { backTo, eligible, goesOn, isOver, LOOK_AGAIN_CAPABILITY, LOOK_AGAIN_FOOTNOTE, lookOf, Looks, lookWords, range, willTake } from './look-again';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';

  let { cameraId = null, canWrite }: {
    /** The camera, or null for every one. */
    cameraId?: string | null;
    canWrite: () => boolean;
  } = $props();

  const session = useSession();
  const { client, recorder, catalog, connection } = session;
  const zone = $derived($recorder?.info.timezone ?? 'UTC');
  const can = $derived($recorder?.info.capabilities.includes(LOOK_AGAIN_CAPABILITY) ?? false);

  let now = $state.raw<Reruns | null>(null);
  let failed = $state<string | null>(null);
  const looks = new Looks(client, (next) => { now = next; });
  onDestroy(() => looks.end());
  $effect(() => { if (can) void looks.read(); });

  const look = $derived(now ? lookOf(now.items, cameraId, $catalog?.length ?? 0) : null);
  const offer = $derived(cameraId === null ? now?.offer ?? null : null);

  // --- The sheet -------------------------------------------------------------------------------------------------
  let sheet = $state(false);
  let days = $state.raw<readonly RerunDay[] | null>(null);
  let from = $state(0);
  /** With an offer only video from before the new model is worth it. */
  const before = $derived(offer?.since_us ?? null);
  const chosen = $derived(days && eligible(days, before));

  async function readDays() {
    const read = await client.keptVideo(cameraId);
    days = read.ok ? read.value.days : null;
    return read.ok;
  }
  // The offer is only made when there is something to look at.
  let offered: string | null = null;
  $effect(() => {
    if (!offer || offered === offer.model) return;
    offered = offer.model;
    void readDays();
  });
  const offers = $derived(!!offer && !!chosen?.length && (!look || isOver(look)));

  async function open() {
    if (!canWrite()) return;
    failed = null;
    if (!(await readDays())) {
      failed = 'The kept video can’t be read now. Try again in a moment.';
      return;
    }
    from = chosen?.at(-1)?.start_us ?? 0;
    sheet = true;
  }

  async function act<T>(what: () => Promise<{ readonly ok: boolean; readonly value?: T }>, or: string) {
    if (!canWrite()) return;
    failed = null;
    const done = await what();
    if (!done.ok) failed = or;
    await looks.read();
  }
  function start() {
    sheet = false;
    const asked = chosen && range(chosen, from);
    const camera_ids = cameraId ? [cameraId] : ($catalog ?? []).map((camera) => camera.id);
    if (asked) void act(() => client.lookAgain({ camera_ids, ...asked }), 'It couldn’t begin. Try again in a moment.');
  }
  const NOT_CHANGED = 'The server didn’t take that. Try again in a moment.';

  let taking = $state.raw<Rerun | null>(null);
  function takeAway() {
    const { id } = taking!;
    taking = null;
    void act(() => client.takeLookAway(id), NOT_CHANGED);
  }
</script>

{#snippet begin()}
  <button type="button" class="nf-btn" disabled={$connection.down} onclick={open} data-look-again-open>Look Again…</button>
{/snippet}
{#snippet offerButtons()}
  <span class="buttons">
    <button type="button" class="nf-btn" disabled={$connection.down} onclick={() => act(() => client.declineLook(offer!.model), NOT_CHANGED)} data-look-again-decline>No Thanks</button>
    {@render begin()}
  </span>
{/snippet}
{#snippet standing()}
  {#if look}
    <span class="stands" data-look-again={look.state}>
      <span data-look-again-words>{lookWords(look, zone)}</span>
      {#if !isOver(look)}
        <span class="bar" role="progressbar" aria-label="Video looked at" aria-valuemin="0" aria-valuemax="100" aria-valuenow={look.total_us ? Math.floor((100 * look.done_us) / look.total_us) : 0}>
          <i style:width="{look.total_us ? (100 * look.done_us) / look.total_us : 0}%"></i>
        </span>
      {/if}
      <span class="buttons">
        {#if goesOn(look)}
          <button type="button" class="nf-btn" disabled={$connection.down} onclick={() => act(() => client.pauseLook(look.id, look.state !== 'paused'), NOT_CHANGED)} data-look-again-pause>{look.state === 'paused' ? 'Continue' : 'Pause'}</button>
          <button type="button" class="nf-btn" disabled={$connection.down} onclick={() => act(() => client.stopLook(look.id), NOT_CHANGED)} data-look-again-stop>Stop</button>
        {/if}
        {#if look.added && look.state !== 'taking_away'}
          <button type="button" class="nf-btn" disabled={$connection.down} onclick={() => { if (canWrite()) taking = look; }} data-look-again-take>Take Away…</button>
        {/if}
      </span>
    </span>
  {/if}
  {#if failed}<span class="failed" role="alert" data-look-again-failed>{failed}</span>{/if}
{/snippet}

{#if can && now && (cameraId || look || offers)}
  <SettingsGroup name="look-again" footnote={LOOK_AGAIN_FOOTNOTE}>
    <SettingsRow id="look-again" title="Look again at kept video"
      help={offers ? `The cameras run on ${modelTitle(offer!.model)} now. It may find more in the video from before.` : look ? undefined : 'Finds what was missed: with a newer detector, or while detection was off.'}
      detail={standing} control={offers ? offerButtons : !look || isOver(look) ? begin : undefined} stack />
  </SettingsGroup>
{/if}

{#if sheet && chosen}
  <ConfirmSheet title="Look again at kept video" confirm={chosen.length ? 'Look Again' : 'Done'} name="look-again" onconfirm={() => (chosen.length ? start() : (sheet = false))} oncancel={() => { sheet = false; }}>
    {#if chosen.length}
      <label class="back">
        <span>Go back to</span>
        <select class="nf-select" bind:value={from} data-look-again-from>
          {#each backTo(chosen, session.serverNowUs(), zone) as day (day.value)}<option value={day.value}>{day.label}</option>{/each}
        </select>
      </label>
      <p data-look-again-takes>{willTake(chosen, from)}</p>
      <p>What it finds is added to Events as “Found later”. You can pause it, stop it, and take away what it added.</p>
    {:else}
      <p data-look-again-none>No video is kept{cameraId ? ' of this camera' : ''}.</p>
    {/if}
  </ConfirmSheet>
{/if}

{#if taking}
  <ConfirmSheet title="Take away {taking.added === 1 ? 'the event' : `the ${taking.added} events`} it added?" confirm="Take Away" name="look-again-take" danger onconfirm={takeAway} oncancel={() => { taking = null; }}>
    <p>{taking.added === 1 ? 'It leaves' : 'They leave'} Events and the timeline, with {taking.added === 1 ? 'its picture' : 'their pictures'}.{goesOn(taking) ? ' The look ends.' : ''}</p>
    <p>Every other event stays, and so does the video.</p>
  </ConfirmSheet>
{/if}

<style>
  .stands {
    display: flex;
    flex-direction: column;
    gap: var(--sw-3);
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    font-variant-numeric: tabular-nums;
    color: var(--sw-text-2);
  }

  .bar {
    display: block;
    height: 6px;
    border-radius: 3px;
    overflow: hidden;
    background: var(--sw-base);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
  }

  .bar i {
    display: block;
    height: 100%;
    background: var(--sw-recorded);
  }

  .buttons {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-3);
  }

  .failed {
    display: block;
    margin-top: var(--sw-2);
    font-size: var(--sw-size-caption);
    color: var(--sw-bad);
  }

  .back {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-3);
    margin: 0 0 10px;
    color: var(--sw-text);
  }
</style>
