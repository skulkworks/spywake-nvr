<!--
  Copy to Other Cameras…: what to copy (Recording, Retention, Video) and onto which
  cameras, Hidden and Disabled ones included (each keeps its state: the server's copy never changes it). The body
  names the source's and every target's version from when the sheet opened. A copy that includes Retention goes
  through the retention estimate and asks first when footage goes; one without it is `POST /settings/copy`.

  Each press of Copy is one attempt: it freezes what it copies and owns its keys, its confirmation, its
  Try Again and its answers. An answer only ever updates the attempt that sent it, and a late one never touches a newer
  attempt's sheet. Attempts belong to the page, not the sheet: Cancel (or closing the sheet) dismisses an attempt, which
  sends nothing more, and what a write already out ended with is said in the sheet, or once it is closed, under the
  Recording group (`onreport`).
-->
<script lang="ts">
  import { get } from 'svelte/store';
  import type { Camera, Section } from '../../lib/sw/api';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { useSession } from '../session-context';
  import { useSettings } from './context';
  import { action, type ActionOutcome, type Item } from './engine';
  import { actionLine, type RowLine as Line } from './lines';
  import { mirrorValues, recordingMirror, type RecordingMirror } from './recording-data';
  import { layersFor, resolve, STREAMS, stopped, streamsWords, type Effect, type PolicyKey, type Stream } from './recording';
  import { copyBody, copyEffect, type RecordingClient } from './recording-writes';
  import { BUSY, CHANGING, ENDED, ESTIMATING, NOT_ESTIMATED, RetentionFlow, type RetentionStep } from './retention';
  import RetentionSheet from './RetentionSheet.svelte';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import SheetOffline from './SheetOffline.svelte';

  let { sourceId, mirror, parent, timeZone, onclose, ondone, onreport }: {
    sourceId: string;
    mirror: RecordingMirror;
    /** The page's scope: the attempts belong to it, and outlive the sheet. */
    parent: Scope;
    timeZone: string;
    onclose: () => void;
    /** Copied: what to say under the group. */
    ondone: (words: string) => void;
    /** What an attempt's write still out when the sheet closed ended with, for under the group. */
    onreport: (line: Line) => void;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const client: RecordingClient = session.client;
  const { catalog, recorder } = session;
  const timedStills = $derived(($recorder?.info.capabilities ?? []).includes('stills.timed'));
  const { connection } = settings;
  // svelte-ignore state_referenced_locally
  const scope = parent;
  // svelte-ignore state_referenced_locally
  const source = sourceId;
  // Kept from when the sheet opened: a prop isn't there once the sheet is gone, and a report can come after.
  // svelte-ignore state_referenced_locally
  const report = onreport;
  /** The sheet closed: its attempts are dismissed, and what is still out reports under the group. */
  let closed = false;
  $effect(() => () => {
    closed = true;
    if (current) dismiss(current);
  });

  /** The versions the person's choice began from: taken as the sheet opens, and again after a 412. */
  // svelte-ignore state_referenced_locally
  let versions: ReadonlyMap<string, number> = new Map([...mirror.cameras].map(([id, item]) => [id, item.version]));
  /**
   * The cameras a 412's read found, newer than the mirror's: the sheet shows what they copy and stop, and the next Copy
   * sends their versions, so the warnings and the request use the same items.
   */
  let fresh = $state.raw<ReadonlyMap<string, Item<Camera>>>(new Map());
  /** The mirror's cameras with each newer one a read found. */
  function newest(cameras: ReadonlyMap<string, Item<Camera>>): Map<string, Item<Camera>> {
    const out = new Map(cameras);
    for (const [id, item] of fresh) if (item.version > (out.get(id)?.version ?? -1)) out.set(id, item);
    return out;
  }
  /** The layers the sheet shows: the mirror's, with what reads found. */
  const values = $derived(mirrorValues({ ...mirror, cameras: newest(mirror.cameras) }));
  /** The same, as they are at this moment (the mirror read now, not as the sheet last drew). */
  const valuesNow = () => {
    const now = recordingMirror(get(session.entries));
    return mirrorValues({ ...now, cameras: newest(now.cameras) });
  };
  const name = (id: string) => mirror.cameras.get(id)?.value.name ?? 'A removed camera';
  const others = $derived(($catalog ?? []).filter((camera) => camera.id !== source && mirror.cameras.has(camera.id)));

  let sections = $state<Record<Section, boolean>>({ recording: true, retention: true, video: false, camera_events: false });
  let picked = $state<string[]>([]);

  /**
   * One press of Copy: the sections, the targets and the versions taken once, when it is
   * pressed. Its request, estimate, sheet, Try Again and result line all use these, never the checkboxes, which may
   * change meanwhile. `effect` is what it copies as the page knew it then (`copyEffect`): anything that would change
   * it (a 412's read, the source's inherited values) is compared with it. `versions` are replaced only by a 412's read.
   */
  type Attempt = {
    readonly sections: readonly Section[];
    readonly targets: readonly string[];
    readonly effect: string;
    versions: ReadonlyMap<string, number>;
    /** Its estimate and apply, when it copies Retention through the estimate. */
    flow: RetentionFlow<never> | null;
    /** Cancelled, or its sheet closed: nothing more is sent from it. */
    dismissed: boolean;
    /** Its `POST /settings/copy` was sent (an apply's is its flow's `wrote`). */
    wrote: boolean;
  };

  /** The attempt the sheet's line and buttons belong to: the last Copy pressed. */
  let current = $state.raw<Attempt | null>(null);
  /** Its request or estimate is out: Copy waits for it (a dismissed one frees the sheet at once). */
  let working = $state(false);
  /** The current attempt's line, with its own Try Again. */
  let line = $state.raw<{ readonly line: Line; readonly retry?: () => void } | null>(null);
  /** What an earlier attempt's write ended with, after a newer one took the sheet. */
  let earlier = $state.raw<Line | null>(null);
  /** The current attempt's confirmation: only that attempt's answers touch it. */
  let ask = $state.raw<{ readonly attempt: Attempt; readonly step: Extract<RetentionStep<never>, { kind: 'ask' }>; readonly working: boolean } | null>(null);
  const chosen = $derived((['recording', 'retention', 'video', 'camera_events'] as const).filter((section) => sections[section]));
  const ready = $derived(chosen.length > 0 && picked.length > 0 && !working && !$connection.down);

  /** The streams each target would stop recording: copying Recording gives it the source's modes. */
  const stops = $derived.by(() => {
    if (!sections.recording) return [];
    const from = layersFor({ kind: 'camera', id: source }, values);
    if (!from) return [];
    const modes = Object.fromEntries(STREAMS.map((stream) => [stream, resolve(from, stream, 'mode').value])) as Record<Stream, unknown>;
    const effects: Effect[] = picked.flatMap((id) => {
      const to = layersFor({ kind: 'camera', id }, values);
      if (!to) return [];
      const before = Object.fromEntries(STREAMS.map((stream) => [stream, { mode: resolve(to, stream, 'mode').value }])) as Record<Stream, Record<PolicyKey, unknown>>;
      const after = Object.fromEntries(STREAMS.map((stream) => [stream, { mode: modes[stream] }])) as Record<Stream, Record<PolicyKey, unknown>>;
      return [{ cameraId: id, before, after }];
    });
    return stopped(effects);
  });

  function toggle(id: string, on: boolean) {
    picked = on ? [...picked, id] : picked.filter((each) => each !== id);
  }

  const doneWords = (count: number) => `Copied to ${count === 1 ? '1 camera' : `${count} cameras`}.`;
  /** A retry after a 412 found the copy would now do something else: the sheet shows it again. */
  const CHANGED = 'Changed on another device a moment ago, so nothing was copied. Check what’s copied and copy again.';
  /** A 412 whose read failed: the attempt ends, never sending the old body again. */
  const UNREAD = 'Changed on another device a moment ago, and couldn’t be read again, so nothing was copied.';
  const UNCONFIRMED_COPY = 'Couldn’t confirm the copy. Check the cameras before copying again.';

  /** Copy pressed: what the sheet shows now, taken once. */
  function freeze(): Attempt {
    const targets = [...picked];
    return { sections: [...chosen], targets, versions: new Map(versions), effect: copyEffect(source, chosen, targets, valuesNow()), flow: null, dismissed: false, wrote: false };
  }

  const body = (attempt: Attempt) => copyBody(source, [...attempt.sections], attempt.versions, attempt.targets);

  /**
   * After a 412: the source and the attempt's targets as the server has them, from the mirror where it has moved past
   * the versions sent, otherwise read, with what the copy would now do. Null when a read failed.
   */
  async function reread(sent: Attempt): Promise<{ readonly versions: ReadonlyMap<string, number>; readonly effect: string; readonly items: ReadonlyMap<string, Item<Camera>> } | null> {
    const now = recordingMirror(get(session.entries));
    const items = new Map<string, Item<Camera>>();
    const next = new Map(sent.versions);
    for (const id of [source, ...sent.targets]) {
      const mirrored = now.cameras.get(id);
      if (mirrored && mirrored.version > (sent.versions.get(id) ?? -1)) {
        next.set(id, mirrored.version);
        continue;
      }
      const read = await client.camera(id, scope.signal);
      if (!scope.alive || !read.ok) return null;
      items.set(id, { version: read.value.version, value: read.value.value });
      next.set(id, read.value.version);
    }
    const cameras = newest(now.cameras);
    for (const [id, item] of items) if (item.version > (cameras.get(id)?.version ?? -1)) cameras.set(id, item);
    return { versions: next, effect: copyEffect(source, sent.sections, sent.targets, mirrorValues({ ...now, cameras })), items };
  }

  /**
   * The sheet takes the items a read found and their versions: what it shows (the stop warnings) and the next Copy
   * both start from them.
   */
  function adopt(found: { readonly versions: ReadonlyMap<string, number>; readonly items: ReadonlyMap<string, Item<Camera>> }) {
    versions = new Map([...versions, ...found.versions]);
    const next = new Map(fresh);
    for (const [id, item] of found.items) if (item.version > (next.get(id)?.version ?? -1)) next.set(id, item);
    fresh = next;
  }

  /** Dismisses an attempt: nothing more is sent from it, and the sheet is free for another Copy. */
  function dismiss(attempt: Attempt) {
    attempt.dismissed = true;
    attempt.flow?.dismiss();
    if (ask?.attempt === attempt) ask = null;
    if (current === attempt) working = false;
  }

  /**
   * What an attempt's answer says. The current, live attempt updates the sheet (its confirmation, its line, or Copied);
   * any other only reports what its write ended with: in the sheet's line for earlier attempts while the sheet is open,
   * under the group once it is closed, and never on a newer attempt's confirmation.
   */
  function settle(attempt: Attempt, result: { readonly kind: 'done' } | { readonly kind: 'line'; readonly line: Line; readonly retry?: boolean } | { readonly kind: 'ask'; readonly step: Extract<RetentionStep<never>, { kind: 'ask' }> } | { readonly kind: 'quiet' }) {
    const live = !closed && current === attempt && !attempt.dismissed;
    if (!live) {
      // An attempt that wrote nothing changed nothing: its sheet was closed, there is nothing to say.
      if (!attempt.wrote && !attempt.flow?.wrote) return;
      const words = result.kind === 'done' ? { tone: 'slow' as const, text: doneWords(attempt.targets.length) } : result.kind === 'line' ? result.line : null;
      if (!words) return;
      if (closed) report(words);
      else if (current === attempt) line = { line: words };
      else earlier = words;
      return;
    }
    working = false;
    if (result.kind === 'done') {
      ondone(doneWords(attempt.targets.length));
      return;
    }
    if (result.kind === 'ask') {
      ask = { attempt, step: result.step, working: false };
      return;
    }
    ask = null;
    if (result.kind === 'line') line = { line: result.line, ...(result.retry ? { retry: () => { void run(attempt); } } : {}) };
  }

  /** A retention step as the attempt's answer. */
  function stepResult(step: RetentionStep<never>): Parameters<typeof settle>[1] {
    switch (step.kind) {
      case 'saved': return { kind: 'done' };
      case 'ask': return { kind: 'ask', step };
      case 'ended': return { kind: 'line', line: { tone: 'slow', text: ENDED } };
      case 'changing': return { kind: 'line', line: { tone: 'slow', text: CHANGING }, retry: true };
      // Try Again estimates the same attempt again: resumed with its key while its proposal holds.
      case 'busy': return { kind: 'line', line: { tone: 'bad', text: BUSY, action: { label: 'Try Again', kind: 'try-again' } }, retry: true };
      case 'not-estimated': return { kind: 'line', line: { tone: 'bad', text: NOT_ESTIMATED, action: { label: 'Try Again', kind: 'try-again' } }, retry: true };
      case 'outcome': {
        const outcome = step.outcome;
        if (outcome.kind === 'conflict') return { kind: 'line', line: { tone: 'slow', text: UNREAD } };
        if (outcome.kind === 'refused') return { kind: 'line', line: actionLine({ kind: 'refused', status: outcome.status, code: outcome.code, message: outcome.message }, () => '')! };
        if (outcome.kind === 'unclear') return { kind: 'line', line: { tone: 'bad', text: UNCONFIRMED_COPY } };
        return { kind: 'quiet' };
      }
    }
  }

  /** A copy with Retention, through the estimate: its body from the attempt, what it does from the items as they are. */
  function retentionFlow(attempt: Attempt): RetentionFlow<never> {
    return new RetentionFlow<never>(client, scope.context(settings.engine), {
      propose: () => {
        const next = body(attempt);
        // What the copy does now, the source's inherited values included: a change from what was pressed asks again,
        // even when nothing goes.
        return next ? { kind: 'ready', body: { kind: 'copy', value: next }, effect: copyEffect(source, attempt.sections, attempt.targets, valuesNow()) } : { kind: 'outcome', outcome: { kind: 'gone' } };
      },
      refresh: async () => {
        const found = await reread(attempt);
        if (!found) return { kind: 'conflict', current: null, wanted: null as never, moved: [] };
        attempt.versions = found.versions;
        adopt(found);
        return null;
      },
      applied: () => {},
      unclear: async () => ({ kind: 'unclear', observed: null }),
    }, attempt.effect);
  }

  /** Copy pressed: a new attempt, from what the sheet shows now. */
  function copy() {
    if (!ready || !settings.canWrite()) return;
    const attempt = freeze();
    if (!body(attempt)) return;
    current = attempt;
    earlier = null;
    void run(attempt);
  }

  /** Runs an attempt (pressed, or Try Again on it): never the checkboxes as they are now. */
  async function run(attempt: Attempt) {
    if (attempt.dismissed || working || !settings.canWrite()) return;
    working = true;
    line = null;
    if (attempt.sections.includes('retention')) {
      line = { line: { tone: 'info', text: ESTIMATING } };
      attempt.flow ??= retentionFlow(attempt);
      const step = await attempt.flow.estimate();
      if (!scope.alive) return;
      if (current === attempt && line?.line.text === ESTIMATING) line = null;
      settle(attempt, stepResult(step));
      return;
    }
    settle(attempt, await direct(attempt));
  }

  /** `POST /settings/copy` for the attempt, sent once more with fresh versions after a 412 when it copies the same. */
  async function direct(attempt: Attempt): Promise<Parameters<typeof settle>[1]> {
    for (let tries = 0; ; tries++) {
      const now = body(attempt);
      if (!now) return { kind: 'quiet' };
      if (attempt.dismissed) return { kind: 'quiet' };
      attempt.wrote = true;
      const outcome: ActionOutcome<unknown> = await action(scope.context(settings.engine), (key, signal) => client.copySettings(now, key, signal),
        { halt: () => attempt.dismissed });
      if (!scope.alive) return { kind: 'quiet' };
      if (outcome.kind === 'refused' && outcome.status === 412 && tries === 0 && !attempt.dismissed) {
        // Sent once more with the versions the server has, unless the copy would now do something else.
        const found = await reread(attempt);
        if (!scope.alive) return { kind: 'quiet' };
        // The read failed: the attempt ends here, never sending the old body again.
        if (!found) return { kind: 'line', line: { tone: 'slow', text: UNREAD } };
        adopt(found);
        if (found.effect !== attempt.effect) return { kind: 'line', line: { tone: 'slow', text: CHANGED } };
        attempt.versions = found.versions;
        continue;
      }
      if (outcome.kind === 'done') return { kind: 'done' };
      if (outcome.kind === 'unclear' || outcome.kind === 'pending') return { kind: 'line', line: { tone: 'bad', text: UNCONFIRMED_COPY } };
      const words = actionLine(outcome, () => '');
      const later = outcome.kind === 'refused' && (outcome.status === 429 || outcome.status === 503);
      return words ? { kind: 'line', line: later ? { ...words, action: { label: 'Try Again', kind: 'try-again' } } : words, retry: later } : { kind: 'quiet' };
    }
  }

  async function confirmAsk() {
    const open = ask;
    if (!open || open.working || !settings.canWrite() || !open.attempt.flow) return;
    ask = { ...open, working: true };
    const step = await open.attempt.flow.apply();
    if (!scope.alive) return;
    settle(open.attempt, stepResult(step));
  }

  /** Cancel on the confirmation: its attempt is dismissed; an apply already out still says how it ended. */
  function cancelAsk() {
    const open = ask;
    if (open) dismiss(open.attempt);
  }

  const sourceName = $derived(name(source));
  /** The retention sheet's title, naming the attempt's targets. */
  const retentionTitle = (attempt: Attempt) => `Copy ${sourceName}’s retention to ${attempt.targets.length === 1 ? name(attempt.targets[0]) : `${attempt.targets.length} cameras`}?`;
</script>

{#if ask}
  <RetentionSheet title={retentionTitle(ask.attempt)}
    preview={ask.step.preview} again={ask.step.again} busy={ask.working} {timeZone} cameraName={name} single={false}
    onconfirm={confirmAsk} oncancel={cancelAsk} />
{:else}
  <SettingsDialog title={`Copy ${sourceName}’s Settings`} name="copy" {onclose}>
    {#if $connection.down}<SheetOffline />{/if}
    <fieldset class="what">
      <legend>What to copy</legend>
      <label><input type="checkbox" bind:checked={sections.recording} data-copy-section="recording" /> <span>Recording<span class="help">{timedStills ? 'What each stream records, full-size stills, and before and after an event' : 'What each stream records, and before and after an event'}</span></span></label>
      <label><input type="checkbox" bind:checked={sections.retention} data-copy-section="retention" /> <span>Retention<span class="help">How long footage is kept, the space it may use, and where it’s saved</span></span></label>
      <label><input type="checkbox" bind:checked={sections.video} data-copy-section="video" /> <span>Camera video<span class="help">The video settings wanted from the camera. Nothing reaches a camera until its video is changed on its page.</span></span></label>
      <label><input type="checkbox" bind:checked={sections.camera_events} data-copy-section="camera_events" /> <span>Camera’s own events<span class="help">How each camera’s own events are used</span></span></label>
    </fieldset>
    <fieldset class="to">
      <legend>To</legend>
      {#each others as camera (camera.id)}
        <label data-copy-target={camera.id}>
          <input type="checkbox" checked={picked.includes(camera.id)} onchange={(event) => toggle(camera.id, event.currentTarget.checked)} />
          <span>{camera.name}{#if camera.state !== 'active'}<span class="tag" data-copy-state={camera.state}>{camera.state === 'hidden' ? 'Hidden' : 'Disabled'}</span>{/if}</span>
        </label>
      {:else}
        <p class="help">There are no other cameras.</p>
      {/each}
    </fieldset>
    <p class="help">The values are copied as the camera’s own, as {sourceName} has them now. Each camera keeps its state{#if others.some((camera) => camera.state !== 'active')}: a hidden or disabled camera stays as it is{/if}.</p>
    {#each stops as stop (stop.cameraId)}
      <p class="stop" data-copy-stops={stop.cameraId}>{name(stop.cameraId)} stops recording its {streamsWords(stop.streams)}. Footage already recorded stays.</p>
    {/each}
    {#if earlier}<RowLine line={earlier} onaction={() => {}} />{/if}
    {#if line}<RowLine line={line.line} onaction={() => line?.retry?.()} />{/if}
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="btn" onclick={onclose}>Cancel</button>
      <button type="button" class="btn main" disabled={!ready} onclick={() => void copy()} data-copy-confirm>Copy</button>
    </div>
  </SettingsDialog>
{/if}

<style>
  fieldset {
    margin: 0 0 var(--sw-5);
    padding: 0;
    border: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sw-3);
  }

  legend {
    margin-bottom: var(--sw-3);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--sw-text-3);
  }

  label {
    display: flex;
    align-items: flex-start;
    gap: var(--sw-3);
    font-size: var(--sw-size-small);
    color: var(--sw-text);
  }

  input[type='checkbox'] {
    margin-top: 2px;
    accent-color: var(--sw-accent);
  }

  .help {
    display: block;
    margin: 2px 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .tag {
    margin-left: var(--sw-3);
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--sw-control);
    font-size: 11px;
    color: var(--sw-text-2);
  }

  .stop {
    margin: var(--sw-3) 0 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-slow);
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
    .btn,
    label {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
