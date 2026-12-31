<!--
  Use Defaults for one camera's recording: "Use the defaults for Side gate's recording?"
  with each value that will change, from the camera's own to what its preset or the defaults give. Only the camera's
  recording and retention values go; its camera video and detection settings stay. It may shorten retention, so it
  goes through the estimate: when footage goes the sheet shows the server's figures and asks Delete Older Footage.

  Use Defaults is one attempt: it belongs to the page, not the sheet, so closing the sheet while its
  write is out doesn't drop the write's outcome: Cancel dismisses the attempt (nothing more is sent from it, no replay
  included), and what the write already out ended with is said on the camera's row through `onreport`.
-->
<script lang="ts">
  import { get } from 'svelte/store';
  import type { Camera } from '../../lib/sw/api';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { useSession } from '../session-context';
  import { POLICY_KEYS, recordChoice } from './camera-facts';
  import { useSettings } from './context';
  import { ItemWriter, type Outcome } from './engine';
  import { outcomeLine, type RowLine as Line } from './lines';
  import {
    durationWords, effects, hasOwnRecording, keepWords, policyFields, sizeWords, STREAMS, timedStillsEvery, timedStillsWords, useDefaultChange, type PolicyKey, type Target,
  } from './recording';
  import { mirrorValues, recordingMirror, type RecordingMirror } from './recording-data';
  import { policyAdapter, type RecordingClient } from './recording-writes';
  import { BUSY, CHANGING, ENDED, ESTIMATING, itemPlan, NOT_ESTIMATED, RetentionFlow, type RetentionPlan, type RetentionStep } from './retention';
  import RetentionSheet from './RetentionSheet.svelte';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import SheetOffline from './SheetOffline.svelte';

  let { cameraId, mirror, parent, timeZone, onclose, onreport }: {
    cameraId: string;
    mirror: RecordingMirror;
    /** The page's scope: the attempt belongs to it, and outlives the sheet. */
    parent: Scope;
    timeZone: string;
    onclose: () => void;
    /** What a write still out when the sheet closed ended with, for the camera's row (null: nothing to say). */
    onreport: (cameraId: string, line: Line | null) => void;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const client: RecordingClient = session.client;
  const { connection } = settings;
  // svelte-ignore state_referenced_locally
  const scope = parent;
  // Kept from when the sheet opened: a prop isn't there once the sheet is gone, and the report comes after.
  // svelte-ignore state_referenced_locally
  const report = onreport;
  // svelte-ignore state_referenced_locally
  const camera = cameraId;
  /** The sheet closed: what is still out reports on the camera's row, and nothing more starts. */
  let closed = false;
  /** The attempt's estimate and apply, once Use Defaults was pressed. */
  let attempt: RetentionFlow<unknown> | null = null;
  /** Whether a write of the attempt was sent: only then is there an outcome to report after the sheet closed. */
  let sent = false;
  $effect(() => () => {
    closed = true;
    attempt?.dismiss();
  });
  // svelte-ignore state_referenced_locally
  const target: Target = { kind: 'camera', id: cameraId };
  const mirrored = () => recordingMirror(get(session.entries)).cameras.get(cameraId) ?? null;
  // svelte-ignore state_referenced_locally
  const writer = new ItemWriter<unknown>(policyAdapter<unknown>(client, target, mirrored), scope.context(settings.engine), mirror.cameras.get(cameraId) ?? null);
  $effect(() => {
    const item = mirror.cameras.get(cameraId);
    if (item) writer.observe(item);
  });
  // The baseline is taken as the sheet opens.
  const baseline = writer.item ? writer.begin() : null;
  const change = useDefaultChange<unknown>(target, STREAMS, POLICY_KEYS);
  const name = $derived(mirror.cameras.get(cameraId)?.value.name ?? 'This camera');
  const locationName = (id: unknown) => typeof id === 'string' ? mirror.locations.get(id)?.name ?? 'A removed location' : 'Nowhere';

  /**
   * What Use Defaults does to the camera when its item is `value`, over the presets and defaults in `over`: each value
   * that changes, from what the camera has to what it will follow.
   */
  function proposal(value: unknown, over: ReturnType<typeof mirrorValues>): readonly string[] {
    const base = { ...over, cameras: new Map([...over.cameras, [cameraId, value as Camera]]) };
    const reached = effects(target, change.apply(value), base).find((each) => each.cameraId === cameraId);
    if (!reached) return [];
    const out: string[] = [];
    const before = reached.before;
    const after = reached.after;
    const mode = (side: typeof before) => recordChoice(side.main.mode, side.sub.mode)?.label ?? 'Not set';
    if (mode(before) !== mode(after)) out.push(`Record: ${mode(before)} → ${mode(after)}`);
    if (timedStillsEvery(before.main.timed_stills) !== timedStillsEvery(after.main.timed_stills)) {
      out.push(`Full-size stills: ${timedStillsWords(before.main.timed_stills)} → ${timedStillsWords(after.main.timed_stills)}`);
    }
    const rows: [PolicyKey, string, (value: unknown) => string][] = [
      ['pre_roll_us', 'Before an event', durationWords], ['post_roll_us', 'After an event', durationWords],
      ['max_age_us', 'Keep footage', keepWords], ['max_bytes', 'Use at most', sizeWords], ['location_id', 'Save to', locationName],
    ];
    for (const [key, title, words] of rows) {
      const same = before.main[key] === before.sub[key] && after.main[key] === after.sub[key];
      if (same) {
        if (before.main[key] !== after.main[key]) out.push(`${title}: ${words(before.main[key])} → ${words(after.main[key])}`);
        continue;
      }
      for (const stream of STREAMS) {
        if (before[stream][key] !== after[stream][key]) out.push(`${title} (${stream}): ${words(before[stream][key])} → ${words(after[stream][key])}`);
      }
    }
    return out;
  }

  /** What Use Defaults does now: from the writer's newest item, the presets and the defaults. */
  function proposalNow() {
    const item = writer.item;
    return item ? proposal(item.value, mirrorValues(recordingMirror(get(session.entries)))) : null;
  }

  /** The sheet's list, from the camera, presets and defaults as they are now: it follows them while the sheet is open. */
  const changes = $derived.by(() => {
    const item = mirror.cameras.get(cameraId);
    return item ? proposal(item.value, mirrorValues(mirror)) : [];
  });

  let working = $state(false);
  let line = $state.raw<Line | null>(null);
  let ask = $state.raw<{
    readonly flow: RetentionFlow<unknown>; readonly step: Extract<RetentionStep<unknown>, { kind: 'ask' }>; readonly working: boolean;
    /** The list the estimate was made from. */
    readonly list: readonly string[];
  } | null>(null);
  /** What the camera has, in a line's words. */
  const say = (value: unknown) => (value && hasOwnRecording(value as Camera) ? 'its own values' : 'the defaults');

  function show(step: RetentionStep<unknown> | { kind: 'outcome'; outcome: Outcome<unknown> }, flow: RetentionFlow<unknown> | null) {
    if (closed) {
      // The sheet is gone: a write that was out says how it ended on the camera's row.
      if (!(sent || attempt?.wrote) || step.kind === 'saved' || step.kind === 'ask') return;
      const words = step.kind === 'ended' ? { tone: 'slow' as const, text: ENDED }
        : step.kind === 'outcome' ? outcomeLine(step.outcome, { say, shown: writer.item?.value ?? null }) : null;
      report(camera, words);
      return;
    }
    if (step.kind === 'saved') {
      onclose();
      return;
    }
    if (step.kind === 'ask' && flow) {
      ask = { flow, step, working: false, list: step.shows ?? [] };
      return;
    }
    ask = null;
    if (step.kind === 'ended') line = { tone: 'slow', text: ENDED };
    else if (step.kind === 'changing') line = { tone: 'slow', text: CHANGING };
    else if (step.kind === 'busy') line = { tone: 'bad', text: BUSY, action: { label: 'Try Again', kind: 'try-again' } };
    else if (step.kind === 'not-estimated') {
      // Try Again asks about the same estimate again, with its key.
      unresolved = flow;
      line = { tone: 'bad', text: NOT_ESTIMATED, action: { label: 'Try Again', kind: 'try-again' } };
    }
    else if (step.kind === 'outcome') {
      if (step.outcome.kind === 'saved' || step.outcome.kind === 'stopped' || step.outcome.kind === 'forbidden') {
        onclose();
        return;
      }
      line = outcomeLine(step.outcome, { say, shown: writer.item?.value ?? null });
    }
  }

  /** An estimate that had no answer: Try Again resumes it. */
  let unresolved: RetentionFlow<unknown> | null = null;

  async function tryAgain() {
    const flow = unresolved;
    unresolved = null;
    if (!flow) return useDefaults();
    if (working || !settings.canWrite()) return;
    working = true;
    line = { tone: 'info', text: ESTIMATING };
    try {
      const step = await flow.estimate();
      if (!scope.alive) return;
      line = null;
      show(step, flow);
    } finally {
      working = false;
    }
  }

  /**
   * The estimate's plan: the item plan, with the list each proposal is built from recorded, and asked again when it
   * isn't the list the person agreed to.
   */
  function plan(from: NonNullable<typeof baseline>): RetentionPlan<unknown> {
    const base = itemPlan(target, writer, from, change, policyFields(target));
    return {
      ...base,
      propose: () => {
        const ready = base.propose();
        if (ready.kind !== 'ready') return ready;
        const list = proposalNow() ?? [];
        return { ...ready, effect: JSON.stringify(list), shows: list };
      },
    };
  }

  async function useDefaults() {
    unresolved = null;
    if (!baseline || working || !settings.canWrite()) return;
    working = true;
    line = null;
    try {
      line = { tone: 'info', text: ESTIMATING };
      const flow = new RetentionFlow(client, scope.context(settings.engine), plan(baseline), JSON.stringify(changes));
      attempt = flow;
      const step = await flow.estimate();
      if (!scope.alive) return;
      line = null;
      show(step, flow);
    } finally {
      working = false;
    }
  }

  async function confirmAsk() {
    const open = ask;
    if (!open || open.working || !settings.canWrite()) return;
    ask = { ...open, working: true };
    sent = true;
    const step = await open.flow.apply();
    if (!scope.alive) return;
    show(step, open.flow);
  }

  const title = $derived(`Use the defaults for ${name}’s recording?`);
</script>

{#snippet list(items: readonly string[] = changes)}
  <ul class="changes" data-use-defaults-changes>
    {#each items as change, index (index)}<li>{change}</li>{/each}
  </ul>
{/snippet}

{#snippet asked()}{@render list(ask?.list ?? changes)}{/snippet}

{#if ask}
  <RetentionSheet {title} preview={ask.step.preview} again={ask.step.again} busy={ask.working} {timeZone}
    cameraName={() => name} single onconfirm={confirmAsk} oncancel={() => { ask?.flow.dismiss(); onclose(); }} extra={asked} />
{:else}
  <SettingsDialog {title} name="use-defaults" {onclose}>
    {#if $connection.down}<SheetOffline />{/if}
    <div class="text">
      {#if changes.length}
        <p>These change to what {mirror.cameras.get(cameraId)?.value.template_id ? 'its preset or the defaults give' : 'the defaults give'}:</p>
        {@render list()}
      {:else}
        <p>Its own values are the same as the defaults, so nothing it records changes.</p>
      {/if}
      <p>Its camera video and detection settings stay.</p>
    </div>
    {#if line}<RowLine {line} onaction={() => void tryAgain()} />{/if}
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="btn" data-autofocus onclick={onclose}>Cancel</button>
      <button type="button" class="btn main" disabled={working || !baseline || $connection.down} onclick={() => void useDefaults()} data-use-defaults-confirm>Use Defaults</button>
    </div>
  </SettingsDialog>
{/if}

<style>
  .text {
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .text p {
    margin: 0 0 10px;
  }

  .changes {
    margin: 0 0 10px;
    padding-left: 18px;
    color: var(--sw-text);
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
    margin-top: var(--sw-6);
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

  .btn.main {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
