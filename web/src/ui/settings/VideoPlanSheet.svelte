<!--
  Change… in a camera's Camera video group: the plan sheet for one
  stream. First the values to change, each left as the camera has it unless one is chosen; Preview asks the server to
  read the camera and changes nothing. Then the plan: each value with the camera's read-back ("not known" where the
  camera didn't say), the ones the camera doesn't support marked, the plan's estimate only when it has one, its
  warnings, and Apply to Camera. Nothing reaches the camera without Apply to Camera; the group then shows how it ended.
  The sheet's requests belong to the scope the group gives it: Cancel, Esc or leaving the page ends it, so a late
  preview answer acts on nothing and nothing is applied.
-->
<script lang="ts">
  import { tick, untrack } from 'svelte';
  import type { Item_for_VideoPlan, Profile, Setting } from '../../lib/sw/api';
  import SettingsDialog from '../SettingsDialog.svelte';
  import {
    draftSettings, emptyDraft, planReview, type Draft, type PlanReview, type SeenFact, type VideoField,
  } from './camera-video';
  import { useSettings } from './context';
  import type { RowLine as Line } from './lines';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import SheetOffline from './SheetOffline.svelte';
  import type { PreviewResult } from './video-plan-run';

  let { stream, cameraId, cameraName, seen, scope, onpreview, onapply, onclose }: {
    stream: Profile;
    cameraId: string;
    cameraName: string;
    /** What the stream shows now, for the fields' hints. */
    seen: readonly SeenFact[];
    /** The sheet's scope: once it ends, its preview's answer is ignored. */
    scope: Scope;
    onpreview: (settings: Setting[]) => Promise<PreviewResult>;
    onapply: (plan: Item_for_VideoPlan, review: PlanReview) => void;
    onclose: () => void;
  } = $props();
  const sheet = untrack(() => scope);

  const settings = useSettings();
  const { connection } = settings;

  let draft = $state<Draft>(emptyDraft());
  let step = $state<'edit' | 'review'>('edit');
  let busy = $state(false);
  let line = $state.raw<Line | null>(null);
  let plan = $state.raw<Item_for_VideoPlan | null>(null);
  let review = $state.raw<PlanReview | null>(null);
  let shown = $state(false);

  const checked = $derived(draftSettings(draft));
  const problem = (field: VideoField) => (shown ? checked.problems[field] : undefined);
  const hint = (key: SeenFact['key']) => seen.find((fact) => fact.key === key)?.text;
  const sizeHint = $derived(hint('size')?.split('×') ?? []);
  const streamName = $derived(stream === 'main' ? 'main stream' : 'sub stream');

  const PREVIEW_REFUSED: Readonly<Record<string, string>> = {
    stale_version: 'This camera was changed on another device a moment ago. Preview again to read it as it is now.',
    invalid_value: 'The server didn’t accept these values. Check them and preview again.',
    rate_limited: 'The server is busy reading other cameras. Try again in a moment.',
    camera_disabled: 'The camera is disabled, so its settings can’t be read.',
    not_found: 'This camera isn’t on the server any more.',
  };

  async function preview(event: SubmitEvent) {
    event.preventDefault();
    shown = true;
    if (busy || !settings.canWrite()) return;
    if (Object.keys(checked.problems).length) return;
    if (!checked.settings.length) {
      line = { tone: 'slow', text: 'Choose at least one value to change.' };
      return;
    }
    busy = true;
    line = null;
    const result = await onpreview(checked.settings);
    // A sheet that was closed meanwhile is gone: its answer does nothing.
    if (!sheet.alive) return;
    busy = false;
    switch (result.kind) {
      case 'plan':
        plan = result.plan;
        review = planReview(result.plan, cameraId);
        step = 'review';
        return;
      case 'refused':
        line = { tone: 'bad', text: PREVIEW_REFUSED[result.code] ?? 'The server didn’t accept this preview.' };
        return;
      case 'unclear':
        line = { tone: 'bad', text: 'Couldn’t confirm the preview: the server didn’t answer. Nothing was sent to the camera. Preview again.' };
        return;
      case 'offline':
        return;
      case 'forbidden':
      case 'stopped':
        onclose();
        return;
    }
  }

  // Apply to Camera is taken once per sheet, before anything is sent.
  let applying = $state(false);
  function apply() {
    if (applying || !plan || review?.kind !== 'ready' || !settings.canWrite()) return;
    applying = true;
    onapply(plan, review);
  }

  function back() {
    step = 'edit';
    plan = null;
    review = null;
  }

  const OPTIONS = { keep: 'Keep as it is', on: 'On', off: 'Off' } as const;

  // Each step takes the focus as it appears (the control that moved it is gone), so Tab and Esc stay in the sheet.
  let body: HTMLElement | undefined = $state();
  let first = true;
  $effect(() => {
    void step;
    if (first) {
      first = false;
      return;
    }
    void tick().then(() => {
      const target = body?.querySelector<HTMLElement>(step === 'edit' ? '[data-video-input="codec"]' : '[data-video-apply]:not(:disabled), [data-video-back]');
      target?.focus();
    });
  });
</script>

<SettingsDialog title="Change {cameraName}’s {streamName}" name="video-plan" {onclose}>
  {#if $connection.down}<SheetOffline />{/if}
  <div bind:this={body}>
  {#if step === 'edit'}
    <form onsubmit={preview} data-video-plan-edit>
      <p class="lead">Choose what to change. Anything left as it is stays as the camera has it. Preview reads the camera and shows what would change; nothing is sent to the camera until Apply to Camera.</p>
      <div class="fields">
        <label class="field">
          <span>Codec</span>
          <select bind:value={draft.codec} data-autofocus data-video-input="codec">
            <option value="">{OPTIONS.keep}{hint('codec') ? ` (${hint('codec')} in the stream)` : ''}</option>
            <option value="avc">H.264</option>
            <option value="hevc">H.265</option>
          </select>
        </label>
        <div class="field">
          <span id="video-size">Picture size</span>
          <div class="size" role="group" aria-labelledby="video-size">
            <input type="text" inputmode="numeric" bind:value={draft.width} placeholder={sizeHint[0] ?? 'Width'} aria-label="Width" data-video-input="width" />
            <span aria-hidden="true">×</span>
            <input type="text" inputmode="numeric" bind:value={draft.height} placeholder={sizeHint[1] ?? 'Height'} aria-label="Height" data-video-input="height" />
          </div>
          {#if problem('size')}<span class="problem">{problem('size')}</span>{/if}
        </div>
        <label class="field">
          <span>Frame rate (pictures a second)</span>
          <input type="text" inputmode="decimal" bind:value={draft.fps} placeholder={hint('fps') ?? 'Keep'} data-video-input="fps" />
          {#if problem('fps')}<span class="problem">{problem('fps')}</span>{/if}
        </label>
        <label class="field">
          <span>Bitrate limit (Mbit/s)</span>
          <input type="text" inputmode="decimal" bind:value={draft.bitrate} placeholder="Keep" data-video-input="bitrate" />
          {#if problem('bitrate_bps')}<span class="problem">{problem('bitrate_bps')}</span>{/if}
        </label>
        <label class="field">
          <span>Bitrate control</span>
          <select bind:value={draft.bitrate_mode} data-video-input="bitrate_mode">
            <option value="">{OPTIONS.keep}</option>
            <option value="cbr">Constant (CBR)</option>
            <option value="vbr">Variable (VBR)</option>
          </select>
        </label>
        <label class="field">
          <span>Quality (the camera’s own level)</span>
          <input type="text" inputmode="numeric" bind:value={draft.quality} placeholder="Keep" data-video-input="quality" />
          {#if problem('quality')}<span class="problem">{problem('quality')}</span>{/if}
        </label>
        <label class="field">
          <span>A key picture every (pictures)</span>
          <input type="text" inputmode="numeric" bind:value={draft.key_interval_frames} placeholder="Keep" data-video-input="key_interval_frames" />
          {#if problem('key_interval_frames')}<span class="problem">{problem('key_interval_frames')}</span>{/if}
        </label>
        {#each [['smart_codec', 'Smart codec'], ['osd_clock', 'Clock the camera adds'], ['osd_title', 'Name the camera adds']] as const as [key, label] (key)}
          <label class="field">
            <span>{label}</span>
            <select bind:value={draft[key]} data-video-input={key}>
              <option value="">{OPTIONS.keep}</option>
              <option value="on">{OPTIONS.on}</option>
              <option value="off">{OPTIONS.off}</option>
            </select>
          </label>
        {/each}
        <label class="field wide">
          <span>Time server</span>
          <input type="text" class="mono" bind:value={draft.time_server} placeholder="Keep" autocomplete="off" spellcheck="false" data-video-input="time_server" />
          <span class="note">The camera’s own clock: it is set for both streams.</span>
          {#if problem('time_server')}<span class="problem">{problem('time_server')}</span>{/if}
        </label>
      </div>
      {#if line}<RowLine {line} />{/if}
      <div class="buttons" data-sheet-buttons>
        <button type="button" class="btn" onclick={onclose}>Cancel</button>
        <button type="submit" class="btn main" disabled={busy || $connection.down} data-video-preview>{busy ? 'Reading the camera…' : 'Preview'}</button>
      </div>
    </form>
  {:else if review}
    <div class="plan" data-video-plan-review={review.kind}>
      {#if review.kind === 'failed'}
        <p class="reason" data-video-plan-reason>{review.reason}</p>
        <p class="lead">Nothing was sent to the camera.</p>
      {:else}
        <p class="lead">What would change on the camera. The server read its values a moment ago; this preview is good for five minutes.</p>
      {/if}
      {#if review.rows.length}
        <table class="rows" data-video-plan-rows>
          <thead><tr><th scope="col">Setting</th><th scope="col">On the camera now</th><th scope="col">Change to</th></tr></thead>
          <tbody>
            {#each review.rows as row (row.key)}
              <tr data-video-plan-row={row.key} data-supported={row.supported}>
                <th scope="row">{row.title}</th>
                <td class:unknown={row.now === null} data-video-plan-now>{row.now ?? 'not known'}</td>
                <td data-video-plan-wanted>
                  {row.wanted}
                  {#if !row.supported}<span class="unsupported" data-video-unsupported>The camera doesn’t support this</span>{:else if row.same}<span class="same">already set</span>{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
      {#if review.kind !== 'failed'}
        {#if review.estimate}<p class="estimate" data-video-plan-estimate>{review.estimate}</p>{/if}
        {#each review.warnings as warning (warning)}<p class="warning" data-video-plan-warning>{warning}</p>{/each}
        {#if review.kind === 'unsupported'}
          <p class="reason" data-video-plan-reason>The camera doesn’t support the values marked, so this can’t be applied. Go back and change them.</p>
        {:else}
          <p class="note">Recording carries on while the camera changes. The server checks the camera afterwards, and puts it back if it can’t.</p>
        {/if}
      {/if}
      <div class="buttons" data-sheet-buttons>
        <button type="button" class="btn" onclick={back} data-video-back>Back</button>
        <button type="button" class="btn" onclick={onclose}>Cancel</button>
        <button type="button" class="btn main" disabled={applying || review.kind !== 'ready' || $connection.down} onclick={apply} data-video-apply>Apply to Camera</button>
      </div>
    </div>
  {/if}
  </div>
</SettingsDialog>

<style>
  form,
  .plan {
    display: flex;
    flex-direction: column;
    gap: var(--sw-5);
  }

  .lead,
  .note,
  .reason,
  .estimate,
  .warning {
    margin: 0;
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .note {
    color: var(--sw-text-3);
  }

  .reason {
    color: var(--sw-slow);
  }

  .estimate {
    color: var(--sw-text);
  }

  .warning {
    color: var(--sw-slow);
  }

  .fields {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: var(--sw-4) var(--sw-5);
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    min-width: 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .wide {
    grid-column: 1 / -1;
  }

  .size {
    display: flex;
    align-items: center;
    gap: var(--sw-2);
  }

  .size input {
    flex: 1;
    min-width: 0;
  }

  .problem {
    color: #ef7b7b;
  }

  input,
  select {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
  }

  .mono {
    font-family: var(--sw-mono);
  }

  .rows {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--sw-size-caption);
  }

  .rows th,
  .rows td {
    padding: 8px var(--sw-3);
    border-bottom: 1px solid var(--sw-hairline);
    text-align: left;
    vertical-align: top;
  }

  .rows thead th {
    font-weight: var(--sw-weight-medium);
    color: var(--sw-text-3);
  }

  .rows tbody th {
    font-weight: var(--sw-weight-medium);
    color: var(--sw-text);
  }

  .rows td {
    color: var(--sw-text);
  }

  .rows td.unknown {
    color: var(--sw-text-3);
    font-style: italic;
  }

  .unsupported,
  .same {
    display: block;
    margin-top: var(--sw-1);
    font-size: 11.5px;
  }

  .unsupported {
    color: #ef7b7b;
  }

  .same {
    color: var(--sw-text-3);
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
  }

  .btn {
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

  .btn.main {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  @media (pointer: coarse) {
    .btn,
    input,
    select {
      min-height: var(--sw-hit-touch);
    }
  }

  @media (max-width: 699px) {
    .fields {
      grid-template-columns: 1fr;
    }

    .buttons {
      flex-direction: column-reverse;
    }
  }
</style>
