<!--
  A camera's Camera video group, in its slot on the camera's page, shown with
  `video.configure`. Main and sub, each with what is known and where it came from: "Seen in the stream" for what health
  measures, "Read from the camera" only for what a plan this page made read back, and "not known" for the rest; never a
  made-up value. Wanted values the camera's policy holds (its own, a preset's, the defaults') are said as wishes only:
  they never reach the camera by themselves.

  Change… opens the plan sheet for that stream (`VideoPlanSheet`). Apply to Camera closes it and the stream's row
  follows the plan until the server says how it ended: Applied, Undone, Not sent or Not known, each with its own line.
  After Applied the server saves the same values as the camera's own camera video values itself, and the line says
  what its save did: saved, not saved because the camera's address or one of those values changed meanwhile (then Review
  Changes offers to save them over what is there now), or refused with its reason. A stale or used plan is never swapped
  for another: the line offers Preview Again, which opens the sheet afresh.

  The runs themselves (preview, apply, following the plan, the own-value save) are `VideoRuns` in
  `camera-video-runs.ts`; this shows what they hold. Everything belongs to the page's scope: leaving the page ends the
  sheet and any plan being followed, so a plan held in the sheet is never applied and a late answer acts on nothing. An
  apply the server accepted still finishes on the camera, and its values are saved as the camera's own.
  What a plan read back is kept while the page is open.
-->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { get } from 'svelte/store';
  import type { Camera, CameraState, Health, Item_for_VideoPlan, Profile } from '../../lib/sw/api';
  import { itemIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import { formatTime } from '../timeline/timezone';
  import { effectiveValue } from './camera-facts';
  import {
    HEAD, readWords, seenFacts, unknownFields, unknownWords, VIDEO_FIELDS, wantedValues, wantedWords, type ReadBacks,
    type Wanted,
  } from './camera-video';
  import { VideoRuns, type OwnReview, type Run, type StreamLines } from './camera-video-runs';
  import { cameraAdapter } from './camera-writes';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import { ItemWriter, type Item } from './engine';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import VideoPlanSheet from './VideoPlanSheet.svelte';

  let { cameraId, cameraName, item, health, cameraState, page }: {
    cameraId: string;
    cameraName: string;
    /** The camera item as the mirror has it. */
    item: Item<Camera> | null;
    health: Health | undefined;
    cameraState: CameraState;
    /** The camera page's scope: the sheet and every plan run inside it. */
    page: { readonly current: () => Scope };
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const { entries, recorder } = session;
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const { connection } = settings;

  const STREAMS: readonly Profile[] = ['main', 'sub'];
  const NAMES: Readonly<Record<Profile, string>> = { main: 'Main', sub: 'Sub' };

  const mirrored = () => itemIn(get(entries), 'camera', cameraId);

  // What plans read from the camera and each stream's lines, as the runs hold them.
  let readBack = $state.raw<ReadBacks>({});
  let lines = $state.raw<Partial<Record<Profile, StreamLines>>>({});
  let busy = $state(false);
  /** The own-value save's review open now (Review Changes), or null. */
  let reviewing = $state.raw<OwnReview | null>(null);
  // A stream whose own-value save is out: its Change… waits for it.
  let saving = $state.raw<Readonly<Record<Profile, boolean>>>({ main: false, sub: false });
  const runs = new VideoRuns({
    cameraId: untrack(() => cameraId),
    plans: session.client,
    engine: settings.engine,
    writer: (context) => {
      const known = mirrored() ?? untrack(() => item);
      return known ? new ItemWriter(cameraAdapter(session.client, untrack(() => cameraId), mirrored), context, known) : null;
    },
    canWrite: settings.canWrite,
    now: () => session.serverNowUs() / 1000,
    changed: () => {
      readBack = runs.readBack;
      lines = runs.lines;
      busy = runs.busy;
      reviewing = runs.reviewing;
      saving = { main: runs.saving('main'), sub: runs.saving('sub') };
    },
  });

  // The group's own teardown ends every scope it holds: the page may stay while the catalog drops the camera.
  onDestroy(() => runs.end());

  /** The open sheet: its stream's run (the scope its preview and a plan it applies belong to). */
  let sheet = $state.raw<Run | null>(null);

  // Every live run's writer hears of each mirror change (never moving a baseline).
  $effect(() => {
    const known = item;
    if (known) untrack(() => runs.observe(known));
  });

  const defaults = $derived(itemIn($entries, 'defaults')?.value);

  /** The wanted values of a stream's policy that are set (not null), with where each was set. */
  function wantedOf(stream: Profile): Wanted[] {
    const camera = item?.value;
    if (!camera) return [];
    const preset = camera.template_id ? itemIn($entries, 'template', camera.template_id)?.value : undefined;
    const leaves = VIDEO_FIELDS.flatMap((field) => (field === 'size' ? ['width', 'height'] : [field])).flatMap((key) => {
      const found = effectiveValue(stream, key, camera, preset, defaults);
      return found && found.value !== null && found.value !== undefined ? [{ key, value: found.value, from: found.source.kind }] : [];
    });
    return wantedValues(leaves);
  }

  const off = $derived(cameraState === 'disabled');
  const management = $derived(item?.value.management ?? null);

  function timeText(at: number): string {
    return formatTime(at * 1_000, timeZone);
  }

  function open(stream: Profile) {
    if (off || !management) return;
    sheet = runs.open(stream, page.current());
  }

  function closeSheet() {
    sheet?.scope.end();
    sheet = null;
  }

  /** Apply to Camera: the sheet closes and the stream's row follows the plan to its end. */
  function apply(run: Run, plan: Item_for_VideoPlan) {
    if (!settings.canWrite()) return;
    sheet = null;
    void runs.apply(run, plan);
  }

  /** "Preview Again": a fresh sheet, never the old plan. */
  function previewAgain(stream: Profile) {
    runs.forget(stream);
    open(stream);
  }

  function factLine(stream: Profile): { seen: string; unknown: string; read: string | null } {
    const streamHealth = health?.streams[stream];
    const live = streamHealth && (streamHealth.state === 'live' || streamHealth.state === 'stalled');
    const seen = live ? seenFacts(streamHealth.probe) : [];
    const read = readBack[stream] ?? null;
    const unknown = unknownFields(seen, read);
    return {
      seen: seen.map((fact) => fact.text).join(' · '),
      unknown: unknownWords(unknown),
      read: read ? readWords(read, timeText) : null,
    };
  }
</script>

<SettingsGroup title="Camera video" name="camera-video"
  footnote="Change… asks the camera for its current values and shows what would change, then Apply to Camera sends it. The result is shown only as the server checked it: Applied, Undone (the camera was put back), Not sent (nothing reached the camera) or Not known.">
  {#each STREAMS as stream (stream)}
    {@const facts = factLine(stream)}
    {@const wanted = wantedOf(stream)}
    {@const done = lines[stream]?.outcome}
    {@const own = lines[stream]?.own}
    <SettingsRow id={stream === 'main' ? 'camera-video' : undefined} title={NAMES[stream]} stack>
      {#snippet control()}
        <button type="button" class="btn" disabled={!item || busy || saving[stream] || off || !management || $connection.down}
          onclick={() => open(stream)} data-video-change={stream}>Change…</button>
      {/snippet}
    </SettingsRow>
    <div class="facts" data-video-stream={stream}>
      {#if off}
        <p data-video-seen>Off while the camera is disabled.</p>
      {:else}
        <p data-video-seen>{#if facts.seen}Seen in the stream: <span data-video-seen-values>{facts.seen}</span>.{:else}Nothing seen in the stream yet.{/if}</p>
      {/if}
      {#if facts.read}<p data-video-read>{facts.read}</p>{/if}
      {#if facts.unknown}
        <p class="unknown" data-video-unknown>{facts.unknown}: not known{management ? ' until Change… asks the camera' : ''}.</p>
      {/if}
      {#if !management}
        <p class="unknown" data-video-no-management>This camera has no management address, so the server can’t read or change its settings. Add one in Connection.</p>
      {/if}
      {#if wanted.length}
        <p class="unknown" data-video-wanted>{wantedWords(wanted)} Only Change… sends values to the camera.</p>
      {/if}
      {#if done === 'applying'}
        <p class="outcome applying" role="status" data-video-outcome="applying">Applying to the camera… Recording carries on. This can take up to three minutes.</p>
      {:else if done}
        <p class="outcome {done.kind}" role="status" data-video-outcome={done.kind} data-video-code={done.code}>
          <b>{HEAD[done.kind]}</b>{done.text.slice(HEAD[done.kind].length)}
          {#if done.again}<button type="button" class="link sw-link" disabled={$connection.down || busy || saving[stream]} onclick={() => previewAgain(stream)} data-video-again>Preview Again</button>{/if}
        </p>
      {/if}
      {#if own}
        {#if own.saved}
          <p class="saved" role="status" data-video-own="saved">{own.text}</p>
        {:else}
          <div data-video-own={own.tone}><RowLine line={own} onaction={() => runs.ownAction(stream)} /></div>
        {/if}
      {/if}
    </div>
  {/each}
</SettingsGroup>

{#if reviewing}
  <!-- The own-value save met a change made on another device. -->
  <ConfirmSheet title="Changed on another device" confirm="Save as Own Values" name="video-own-review"
    onconfirm={() => void runs.closeReview(true)} oncancel={() => void runs.closeReview(false)}>
    <p>This camera’s settings were changed on another device after you previewed. The camera has the values you applied. These are every value Save as Own Values writes, with this camera’s own value on each stream now:</p>
    <table class="review" data-video-own-review={reviewing.stream}>
      <thead><tr><th scope="col">Setting</th><th scope="col">Stream</th><th scope="col">Its own value now</th><th scope="col">On the camera</th></tr></thead>
      <tbody>
        {#each reviewing.rows as row (`${row.stream}.${row.title}`)}
          <tr data-video-own-review-row><th scope="row">{row.title}</th><td>{NAMES[row.stream]}</td><td>{row.now}</td><td>{row.yours}</td></tr>
        {/each}
      </tbody>
    </table>
    <p>Save as Own Values saves what the camera has on top of what the server has now. Cancel keeps it as it is.</p>
  </ConfirmSheet>
{/if}

{#if sheet}
  {@const run = sheet}
  {@const streamHealth = health?.streams[run.stream]}
  <VideoPlanSheet stream={run.stream} {cameraId} {cameraName} scope={run.scope}
    seen={streamHealth && (streamHealth.state === 'live' || streamHealth.state === 'stalled') ? seenFacts(streamHealth.probe) : []}
    onpreview={(wanted) => runs.preview(run, wanted)}
    onapply={(plan) => apply(run, plan)}
    onclose={closeSheet} />
{/if}

<style>
  .btn {
    display: inline-flex;
    align-items: center;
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

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .facts {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    margin-top: -6px;
    padding: 0 var(--sw-6) 12px;
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .facts:not(:last-child) {
    border-bottom: 1px solid var(--sw-hairline);
  }

  .facts p {
    margin: 0;
  }

  .unknown {
    color: var(--sw-text-3);
  }

  .outcome b {
    font-weight: var(--sw-weight-semibold);
  }

  .outcome.applied {
    color: var(--sw-live);
  }

  .outcome.undone,
  .outcome.applying {
    color: var(--sw-slow);
  }

  .outcome.not-sent {
    color: var(--sw-text);
  }

  .outcome.not-known {
    color: #ef7b7b;
  }

  .saved {
    color: var(--sw-text-3);
  }

  .review {
    width: 100%;
    margin: 0 0 10px;
    border-collapse: collapse;
    font-size: var(--sw-size-caption);
  }

  .review th,
  .review td {
    padding: 6px var(--sw-3);
    border-bottom: 1px solid var(--sw-hairline);
    text-align: left;
  }

  .review thead th {
    font-weight: var(--sw-weight-medium);
    color: var(--sw-text-3);
  }

  .link {
    margin-left: var(--sw-2);
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    cursor: pointer;
  }

  .link:disabled {
    opacity: 0.5;
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
    }

    .link {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
