<!--
  The Recording rows of one target: the defaults, a preset or a camera.
  With `stream` unset they are the simple rows (Settings from on a camera, Record, Before and After an event, Keep
  footage, Use at most, Save to, and Main and sub stream separately); with a stream they are that stream's rows on the
  per-stream page. Each row shows its source beside its control ("Default", "From <preset>", or own value with Use
  default; none on the defaults). A simple row whose streams differ shows the main stream's value with "Main stream;
  sub differs" and opens the per-stream page.

  Every change saves at once through the target's writer. Before it is sent it may ask first: Stop
  recording when a stream stops recording, Change Location when cameras record elsewhere, and the retention estimate
  for a limit or the preset a camera follows, which then goes through the estimate's apply instead of the PUT.
-->
<script lang="ts" module>
  import { writable, type Writable } from 'svelte/store';
  import type { Item as WriterItem, ItemWriter } from './engine';

  /**
   * The newest item each writer read (a 412's read, an apply's answer), shared by every set of rows on that writer: the
   * per-stream page's main and sub rows show one item, never one stream ahead of the other.
   */
  const latest = new WeakMap<object, Writable<WriterItem<unknown> | null>>();
  function latestOf(writer: ItemWriter<unknown>): Writable<WriterItem<unknown> | null> {
    let store = latest.get(writer);
    if (!store) {
      store = writable(writer.item);
      latest.set(writer, store);
    }
    return store;
  }
</script>

<script lang="ts">
  import type { Camera, RetentionPreview, TimedStillsStatus } from '../../lib/sw/api';
  import { useSession } from '../session-context';
  import AmountSheet from './AmountSheet.svelte';
  import { RECORD_CHOICES, recordChoice } from './camera-facts';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import LineUnder from './RowLine.svelte';
  import type { Baseline, Change, Outcome, Progress } from './engine';
  import { outcomeLine, SAVING, UNCONFIRMED, type RowLine } from './lines';
  import PopUp, { type PopUpChoice } from './PopUp.svelte';
  import {
    conflictWords, DAY, effects, entry, estimated, GIGABYTE, KEEP_CHOICES, keepWords, durationWords, layersFor, MAIN_ONLY_KEYS, MODE_CHOICES, moved, outcomeWords, ownOrigin, policyFields, presetChange,
    recordChange, recordWords, resolve, rowValue, setChange, SIZE_CHOICES, sizeWords, sourceWords, stopped, streamsWords,
    TIMED_STILLS_CHOICES, timedStillsCameraFigures, timedStillsEstimateFor, timedStillsEvery, timedStillsHelp, timedStillsWords,
    useDefaultChange, type PolicyKey, type Resolved, type RowValue, type Stream, type Target,
  } from './recording';
  import { leafKey } from './fields';
  import { mirrorValues, type RecordingMirror } from './recording-data';
  import { itemOf } from './recording-page';
  import { moveSheet, type RecordingClient } from './recording-writes';
  import { BUSY, CHANGING, ENDED, ESTIMATING, itemPlan, NOT_ESTIMATED, RetentionFlow, type RetentionStep } from './retention';
  import RetentionSheet from './RetentionSheet.svelte';
  import type { Scope } from './scope';
  import SettingsRow from './SettingsRow.svelte';
  import { turn } from './turns';

  let { target, writer, scope, stream = null, mirror, connected, streamsHref = null, timeZone, timedStills = false, timedStillsStatus = undefined, timedStillsAll = undefined, serverNowMs = Date.now() }: {
    target: Target;
    /** The target's item writer, owned by the page (one write in flight per item). */
    writer: ItemWriter<unknown>;
    /** The page's scope: the writes and estimates these rows begin belong to it. */
    scope: Scope;
    /** One stream's rows (the per-stream page), or the simple rows. */
    stream?: Stream | null;
    mirror: RecordingMirror;
    /** Whether each footage location is connected now, from `/status`. */
    connected: ReadonlyMap<string, boolean>;
    /** The per-stream page, for Main and sub stream separately and a row whose streams differ. */
    streamsHref?: string | null;
    timeZone: string;
    /** The server has full-size timed stills (`stills.timed`). */
    timedStills?: boolean;
    /** Per-camera timed-still figures from `/status.timed_stills` (camera's Recording group and main stream estimate). */
    timedStillsStatus?: TimedStillsStatus;
    /** All cameras' timed-still figures from `/status.timed_stills` (Defaults and preset daily-size estimates). */
    timedStillsAll?: readonly TimedStillsStatus[];
    /** Server clock in ms, for formatting newest still's time. */
    serverNowMs?: number;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const client: RecordingClient = session.client;
  const { connection } = settings;

  /**
   * The target's item as a write last read it (a 412's read, an apply's answer): shown at once when it is newer than
   * the mirror's, so a conflict line and its row agree before the mirror tells of the change. One per writer, shared
   * by the rows of both streams.
   */
  // svelte-ignore state_referenced_locally
  const read = latestOf(writer);
  /** The layers with `value` as the target's own item. */
  function overlay(base: ReturnType<typeof mirrorValues>, value: unknown): ReturnType<typeof mirrorValues> {
    return {
      defaults: target.kind === 'defaults' ? value as never : base.defaults,
      presets: target.kind === 'preset' ? new Map([...base.presets, [target.id, value as never]]) : base.presets,
      cameras: target.kind === 'camera' ? new Map([...base.cameras, [target.id, value as Camera]]) : base.cameras,
    };
  }
  const values = $derived.by(() => {
    const base = mirrorValues(mirror);
    const mirrored = itemOf(target, mirror);
    return $read && (!mirrored || $read.version > mirrored.version) ? overlay(base, $read.value) : base;
  });
  const layers = $derived(layersFor(target, values));
  const fields = $derived(policyFields(target));
  const presetName = (id: string) => mirror.presets.get(id)?.value.name ?? 'a deleted preset';
  const cameraName = (id: string) => mirror.cameras.get(id)?.value.name ?? 'A removed camera';
  const locationName = (id: unknown) => typeof id === 'string' ? mirror.locations.get(id)?.name ?? 'A removed location' : 'Nowhere';
  const prefix = $derived(stream ? `${stream}-` : '');
  const streams = $derived<readonly Stream[]>(stream ? [stream] : ['main', 'sub']);
  /** The target in words for a sheet's title. */
  const subject = $derived.by(() => {
    if (target.kind === 'camera') return { whose: `${cameraName(target.id)}’s`, where: '' };
    if (target.kind === 'preset') return { whose: '', where: ` on cameras that follow ${presetName(target.id)}` };
    return { whose: '', where: ' on cameras that follow the defaults' };
  });
  const streamWords = $derived(stream ? `${stream} stream ` : '');

  // --- Lines, busy rows and sheets ---

  let lines = $state<Record<string, { readonly line: RowLine; readonly retry?: () => void } | undefined>>({});
  let busy = $state<string | null>(null);
  /** A sheet, with its turn (`release`: one sheet on screen at a time). */
  type Sheet = { readonly release: () => void } & (
    | { readonly kind: 'confirm'; readonly title: string; readonly text: readonly string[]; readonly button: string; readonly resolve: (yes: boolean) => void }
    | { readonly kind: 'retention'; readonly title: string; readonly preview: RetentionPreview; readonly again: boolean; readonly flow: RetentionFlow<unknown>; readonly row: string; readonly working: boolean }
    | { readonly kind: 'amount'; readonly key: 'max_age_us' | 'max_bytes'; readonly title: string; readonly start: number; readonly resolve: (amount: number | null) => void });
  let sheet = $state.raw<Sheet | null>(null);
  /** The open retention sheet's answer, while the person decides. */
  let deciding: ((yes: boolean) => void) | null = null;
  $effect(() => scope.onEnd(() => {
    show(null);
    decide(false);
  }));

  /** Shows `next` (or no sheet), giving back the turn of the one it replaces unless it keeps it. */
  function show(next: Sheet | null) {
    const open = sheet;
    sheet = next;
    if (open && open.release !== next?.release) open.release();
  }

  function decide(yes: boolean) {
    const resolve = deciding;
    deciding = null;
    resolve?.(yes);
  }

  async function ask(title: string, text: readonly string[], button: string): Promise<boolean> {
    const release = await turn(scope.signal);
    if (!release) return false;
    return new Promise((resolve) => { show({ kind: 'confirm', title, text, button, resolve, release }); });
  }

  function answer(yes: boolean) {
    const open = sheet;
    show(null);
    if (open?.kind === 'confirm') open.resolve(yes);
  }

  /** The words of a conflict's current value on a row that writes both streams, naming the stream that moved. */
  type Theirs = (value: unknown, moved: readonly string[]) => string;

  /** Each number field's count of changes not made: a field whose change wasn't made shows the value again. */
  let unmade = $state<Record<string, number>>({});

  /** The line a write's outcome leaves; "Change to…" and "Try Again" make the change again. */
  function showOutcome(row: string, outcome: Outcome<unknown>, say: (value: unknown) => string, retry: () => void, theirs?: Theirs) {
    read.set(writer.item);
    if (outcome.kind !== 'saved') unmade[row] = (unmade[row] ?? 0) + 1;
    const line = outcomeLine(outcome, { say: outcomeWords(outcome, say, theirs), shown: writer.shown?.value ?? writer.item?.value });
    lines[row] = line ? { line, retry } : undefined;
  }

  /** What a retention step that ended means for its row: a line, or nothing (saved). */
  function settle(row: string, flow: RetentionFlow<unknown>, step: RetentionStep<unknown>, title: string, say: (value: unknown) => string, retry: () => void, theirs?: Theirs) {
    read.set(writer.item);
    if (step.kind === 'saved' || step.kind === 'ask') lines[row] = undefined;
    else if (step.kind === 'ended') lines[row] = { line: { tone: 'slow', text: ENDED } };
    else if (step.kind === 'changing') lines[row] = { line: { tone: 'slow', text: CHANGING }, retry };
    else if (step.kind === 'busy') lines[row] = { line: { tone: 'bad', text: BUSY, action: { label: 'Try Again', kind: 'try-again' } }, retry };
    // Try Again on an estimate with no answer asks about the same one again, with its key.
    else if (step.kind === 'not-estimated') lines[row] = { line: { tone: 'bad', text: NOT_ESTIMATED, action: { label: 'Try Again', kind: 'try-again' } }, retry: () => { void resume(row, flow, title, say, retry, theirs); } };
    else showOutcome(row, step.outcome, say, retry, theirs);
  }

  /**
   * One retention change's estimate, the person's answer and its apply, in the item's queue: rows
   * sharing a writer (the per-stream page's main and sub) open one confirmation at a time, and the second is estimated
   * on the version the first left.
   */
  async function runFlow(row: string, flow: RetentionFlow<unknown>, title: string, say: (value: unknown) => string, retry: () => void, theirs?: Theirs) {
    lines[row] = { line: { tone: 'info', text: ESTIMATING } };
    const ran = await writer.exclusive(async (): Promise<RetentionStep<unknown> | { readonly kind: 'closed' }> => {
      if (!scope.alive) return { kind: 'outcome', outcome: { kind: 'stopped' } };
      let next = await flow.estimate();
      while (scope.alive && next.kind === 'ask') {
        const asked = next;
        // Its sheet waits while another is up (Copy, Use Defaults, another row's): one at a time. Asked
        // again, it keeps the turn its sheet has.
        const release = sheet?.kind === 'retention' && sheet.flow === flow ? sheet.release : await turn(scope.signal);
        if (!release || !scope.alive) {
          release?.();
          return { kind: 'closed' };
        }
        lines[row] = undefined;
        const yes = await new Promise<boolean>((resolve) => {
          deciding = resolve;
          show({ kind: 'retention', title, preview: asked.preview, again: asked.again, flow, row, working: false, release });
        });
        if (!yes) return { kind: 'closed' };
        next = await flow.apply();
      }
      return next;
    });
    if (!scope.alive) return;
    // The writer's lifetime ended before the section's turn: it never started.
    const step: RetentionStep<unknown> | { readonly kind: 'closed' } = ran.kind === 'stopped' ? { kind: 'outcome', outcome: { kind: 'stopped' } } : ran;
    if (sheet?.kind === 'retention' && sheet.flow === flow) show(null);
    if (step.kind === 'closed') {
      lines[row] = undefined;
      return;
    }
    settle(row, flow, step, title, say, retry, theirs);
  }

  /** Asks about an estimate again that had no answer, on the same flow. */
  async function resume(row: string, flow: RetentionFlow<unknown>, title: string, say: (value: unknown) => string, retry: () => void, theirs?: Theirs) {
    if (!settings.canWrite() || busy) return;
    busy = row;
    try {
      await runFlow(row, flow, title, say, retry, theirs);
    } finally {
      if (busy === row) busy = null;
    }
  }

  function confirmRetention() {
    const open = sheet;
    if (open?.kind !== 'retention' || open.working || !settings.canWrite()) return;
    show({ ...open, working: true });
    decide(true);
  }

  /** Cancel: the sheet closes and nothing more starts from its attempt; an apply already out still reports. */
  function cancelRetention() {
    if (sheet?.kind === 'retention') sheet.flow.dismiss();
    show(null);
    decide(false);
  }

  // --- Drafts: an edit starts from what its row showed when it began ---

  /** What an open edit started from: the item's baseline and the row's values and sources (of `keys`) as shown then. */
  type Draft = { readonly baseline: Baseline<unknown>; readonly shown: Readonly<Record<string, string>>; readonly keys: readonly PolicyKey[] };
  const drafts = new Map<string, Draft>();

  /**
   * The value and source each of `keys` resolves to on the row's streams, and the preset the camera follows, by field:
   * as the row shows them now, or (`newest`) as the newest items say, the writer's included even before the row shows
   * it.
   */
  function shownNow(keys: readonly PolicyKey[], newest = false): Record<string, string> {
    const over = newest ? newestValues() : values;
    const now = newest ? layersFor(target, over) : layers;
    // Settings from (no keys): the preset the camera follows. A key row: what its keys resolve to, wherever from.
    const shown: Record<string, string> = keys.length ? {} : { template_id: JSON.stringify(target.kind === 'camera' ? over.cameras.get(target.id)?.template_id ?? null : null) };
    for (const key of keys) {
      const targetStreams: readonly Stream[] = MAIN_ONLY_KEYS.includes(key) ? ['main'] : streams;
      for (const each of targetStreams) {
        const resolved = now ? resolve(now, each, key) : null;
        shown[leafKey(each, key)] = JSON.stringify(resolved ? [resolved.value, resolved.source, resolved.presetId ?? null] : null);
      }
    }
    return shown;
  }

  /** The layers with the newest item the writer knows (newer than the mirror's), whether or not the rows show it yet. */
  function newestValues(): ReturnType<typeof mirrorValues> {
    const base = values;
    const item = writer.item;
    const mirrored = itemOf(target, mirror);
    const shown = $read && (!mirrored || $read.version > mirrored.version) ? $read : mirrored;
    return item && (!shown || item.version > shown.version) ? overlay(base, item.value) : base;
  }

  /** The fields whose shown value or source moved since the edit began. */
  function shownMoved(then: Readonly<Record<string, string>>, now: Readonly<Record<string, string>>): string[] {
    return Object.keys(now).filter((field) => then[field] !== now[field]);
  }

  /** An edit begins (a pop-up opens, a field takes focus): its baseline and what the row shows are taken now. */
  function startDraft(row: string, keys: readonly PolicyKey[]) {
    if (!writer.item || busy) return;
    drafts.set(row, draftNow(keys));
  }

  /** An edit from what the row shows now. */
  function draftNow(keys: readonly PolicyKey[]): Draft {
    return { baseline: writer.begin(), shown: shownNow(keys), keys };
  }

  /** An edit ends without a change (a pop-up closed without a choice, a field left, Custom… cancelled). */
  function endDraft(row: string) {
    drafts.delete(row);
  }

  /**
   * A draft ends with its control: a row that became a link to the per-stream page (its streams now
   * differ) has no pop-up or field any more, so the edit that began in it is over, and when the control comes back it
   * starts from what it shows then.
   */
  const controls = $derived.by(() => {
    const live = new Set<string>([`${prefix}record`, 'settings-from']);
    for (const row of keyRows) {
      const current = valueOf(row.key);
      if (current && !(current.differs && streamsHref)) live.add(`${prefix}${row.id}`);
    }
    return live;
  });
  $effect(() => {
    for (const row of [...drafts.keys()]) if (!controls.has(row)) drafts.delete(row);
  });

  /**
   * Makes `change` of the row's `keys` from what the row showed when its control's edit began (its draft, `fromDraft`),
   * or from what it shows now (Use default, Try Again, Change to…): asks first where the change needs
   * it, then saves it, through the estimate when it may shorten retention. A value the row showed that moved
   * before sending is a conflict line, not an overwrite.
   */
  async function commit(row: string, keys: readonly PolicyKey[], change: Change<unknown>, title: string, say: (value: unknown) => string,
    theirs?: Theirs, fromDraft = true, retrying = false) {
    const own = drafts.get(row);
    drafts.delete(row);
    if (!settings.canWrite() || busy || !writer.item) return;
    const draft = (fromDraft ? own : undefined) ?? draftNow(keys);
    const retry = () => { void commit(row, keys, change, title, say, theirs, false, true); };
    busy = row;
    lines[row] = undefined;
    try {
      const baseline = draft.baseline;
      const after = change.apply(baseline.seen ?? baseline.value);
      const reached = effects(target, after, values);
      const stops = stopped(reached);
      if (stops.length) {
        const one = stops.length === 1 && target.kind === 'camera';
        const ok = await ask(
          one ? `Stop recording ${cameraName(stops[0].cameraId)}’s ${streamsWords(stops[0].streams)}?` : `Stop recording on ${stops.length === 1 ? 'a camera' : `${stops.length} cameras`}?`,
          [
            ...(one ? [] : stops.map((each) => `${cameraName(each.cameraId)}: ${streamsWords(each.streams)}.`)),
            'Footage already recorded stays and plays as before. Events are still found and notified.',
          ], 'Stop Recording');
        if (!ok || !scope.alive) return;
      }
      if (change.fields.some((field) => field.endsWith('.location_id') || field === 'template_id')) {
        const moves = moved(reached);
        if (moves.length) {
          const words = moveSheet(moves, target.kind === 'camera', cameraName, locationName);
          const ok = await ask(words.title, words.text, 'Change Location');
          if (!ok || !scope.alive) return;
        }
      }
      if (!settings.canWrite()) return;
      // What the row showed moved (its own value, or one it inherits, the writer's newest item included) since the edit
      // began: nothing is sent.
      const movedNow = (): string[] => shownMoved(draft.shown, shownNow(draft.keys, true));
      const conflict = (moved: readonly string[]): Outcome<unknown> => ({ kind: 'conflict', current: writer.item, wanted: change.apply(baseline.seen ?? baseline.value), moved });
      const movedShown = movedNow();
      if (movedShown.length) {
        showOutcome(row, conflict(movedShown), say, retry, theirs);
        return;
      }
      // A move goes through the estimate too: the stream's limits now apply to what it recorded there before.
      if (estimated(change.fields)) {
        const plan = itemPlan(target, writer, baseline, change, fields);
        // Queued behind another change of this item, the proposal is checked again against what the row showed.
        const flow = new RetentionFlow(client, scope.context(settings.engine), {
          ...plan,
          propose: () => {
            const moved = movedNow();
            return moved.length ? { kind: 'outcome', outcome: conflict(moved) } : plan.propose();
          },
        });
        await runFlow(row, flow, title, say, retry, theirs);
        return;
      }
      const progress = (step: Progress<unknown>) => {
        if (step.kind === 'saving') lines[row] = { line: { tone: 'info', text: SAVING } };
        else if (step.kind === 'read') showOutcome(row, { kind: 'unclear', observed: step.observed }, say, retry);
        else lines[row] = { line: { tone: 'bad', text: UNCONFIRMED } };
      };
      const setting = keyRows.find((each) => row === `${prefix}${each.id}`)?.title ??
        (row === 'settings-from' ? 'Settings from' : 'Record');
      const outcome = await writer.save(baseline, { ...change, retry: retrying }, progress, setting);
      if (!scope.alive) return;
      showOutcome(row, outcome, say, retry, theirs);
    } finally {
      if (busy === row) busy = null;
    }
  }

  // --- Words of a value in the target's item, for conflict and unclear lines ---

  /** The words a row says for `key` of a target's item value (as it resolves over the layers below). */
  function sayer(key: PolicyKey, words: (value: unknown) => string, on: Stream = stream ?? 'main') {
    return (value: unknown) => {
      const next = layersFor(target, overlay(values, value));
      return next ? words(resolve(next, on, key).value) : '';
    };
  }

  const recordSay = (value: unknown) => {
    const main = sayer('mode', (mode) => String(mode), 'main')(value);
    const sub = sayer('mode', (mode) => String(mode), 'sub')(value);
    return recordChoice(main, sub)?.label.toLowerCase() ?? 'another setting';
  };

  /** A Record conflict's current modes in words: the stream that moved by name, when the combined words would read as `wanted`. */
  const recordTheirs = (wanted: string): Theirs => (value, moved) => {
    const next = layersFor(target, overlay(values, value));
    return next ? recordWords(next, moved, wanted) : '';
  };

  // --- Rows ---

  type KeyRow = { readonly key: Exclude<PolicyKey, 'mode'>; readonly id: string; readonly title: string; readonly help?: string };
  const keyRows = $derived<readonly KeyRow[]>([
    ...(timedStills && stream !== 'sub' ? [{ key: 'timed_stills' as const, id: 'timed-stills', title: 'Full-size stills' }] : []),
    { key: 'pre_roll_us', id: 'before-event', title: 'Before an event', help: 'Taken from recent video the server keeps in memory. It can start a little earlier, at the camera’s last full picture before this point, when the server still has the video since then.' },
    { key: 'post_roll_us', id: 'after-event', title: 'After an event' },
    {
      key: 'max_age_us', id: 'keep-footage', title: 'Keep footage',
      help: target.kind === 'defaults'
        ? 'When a drive runs short of space, the oldest main stream footage goes first, then sub, then footage around events. The newest hour is always kept.'
        : 'When a drive runs short of space, the oldest footage goes first whatever is set here.',
    },
    { key: 'max_bytes', id: 'use-at-most', title: 'Use at most', help: stream ? undefined : 'For each camera and stream.' },
    { key: 'location_id', id: 'save-to', title: 'Save to' },
  ]);

  const timedStillsFigures = $derived(
    timedStills && target.kind === 'camera' && !stream
      ? timedStillsCameraFigures(timedStillsStatus, serverNowMs, timeZone)
      : null,
  );
  const timedStillsSizeEstimate = $derived(
    timedStillsEstimateFor(target.kind, timedStillsStatus, timedStillsAll),
  );

  function timedStillsChoices(current: number): PopUpChoice[] {
    const choices: PopUpChoice[] = TIMED_STILLS_CHOICES.map((every) => ({ value: String(every), label: timedStillsWords(every) }));
    if (!(TIMED_STILLS_CHOICES as readonly number[]).includes(current)) choices.push({ value: String(current), label: timedStillsWords(current) });
    return choices;
  }

  /** A row's value and source: one stream's, or the simple row's (the main stream's, with whether sub differs). */
  function valueOf(key: PolicyKey): RowValue | null {
    return layers ? rowValue(layers, target, stream, key) : null;
  }

  const wordsFor = (key: PolicyKey) => (key === 'timed_stills' ? timedStillsWords
    : key === 'pre_roll_us' || key === 'post_roll_us' ? durationWords
    : key === 'max_age_us' ? keepWords : key === 'max_bytes' ? sizeWords : locationName);

  function keepTitle(us: number) {
    const span = us === 0 ? 'until space is needed' : `for ${keepWords(us)}`;
    return target.kind === 'camera' ? `Keep ${subject.whose} ${streamWords}footage ${span}?` : `Keep ${streamWords}footage ${span}${subject.where}?`;
  }

  function sizeTitle(bytes: number) {
    const amount = bytes === 0 ? 'as much space as it needs' : `at most ${sizeWords(bytes)}`;
    return target.kind === 'camera'
      ? `Let each of ${subject.whose} ${stream ? `${stream} stream` : 'streams'} use ${amount}?`
      : `Let each ${stream ? `${stream} stream` : 'stream'}${subject.where} use ${amount}?`;
  }

  /** The estimate's sheet after Change Location, when the move would delete footage at the destination. */
  function saveToTitle(location: unknown) {
    const to = locationName(location);
    return target.kind === 'camera' ? `Record ${subject.whose} ${streamWords}footage to ${to}?` : `Record ${streamWords}footage to ${to}${subject.where}?`;
  }

  function useDefaultTitle(title: string) {
    return target.kind === 'camera' ? `Use the default for ${subject.whose} ${title.toLowerCase()}?` : `Use the default ${title.toLowerCase()} in this preset?`;
  }

  function choose(row: KeyRow, value: unknown) {
    const targetStreams: readonly Stream[] = MAIN_ONLY_KEYS.includes(row.key) ? ['main'] : streams;
    const change = setChange<unknown>(target, targetStreams, row.key, value);
    const title = row.key === 'max_age_us' ? keepTitle(value as number) : row.key === 'max_bytes' ? sizeTitle(value as number)
      : row.key === 'location_id' ? saveToTitle(value) : '';
    const say = row.key === 'timed_stills' ? sayer(row.key, (each) => timedStillsWords(each).toLowerCase(), 'main') : sayer(row.key, wordsFor(row.key));
    void commit(`${prefix}${row.id}`, [row.key], change, title, say, theirsFor(row.key));
  }

  /** A simple row writes both streams: its conflict line names the stream that moved. */
  function theirsFor(key: PolicyKey): Theirs | undefined {
    if (stream || key === 'mode' || MAIN_ONLY_KEYS.includes(key)) return undefined;
    return (value, moved) => {
      const next = layersFor(target, overlay(values, value));
      return next ? conflictWords(next, key, moved, wordsFor(key)) : '';
    };
  }

  function useDefault(row: { readonly id: string; readonly title: string }, keys: readonly PolicyKey[]) {
    const key = keys[0];
    const targetStreams: readonly Stream[] = keys.every((each) => MAIN_ONLY_KEYS.includes(each)) ? ['main'] : streams;
    const say = key === 'mode' && !stream ? recordSay : sayer(key, key === 'mode'
      ? (mode) => MODE_CHOICES.find((each) => each.mode === mode)?.label.toLowerCase() ?? ''
      : key === 'timed_stills' ? (each) => timedStillsWords(each).toLowerCase() : wordsFor(key),
      MAIN_ONLY_KEYS.includes(key) ? 'main' : undefined);
    const change = useDefaultChange<unknown>(target, targetStreams, keys);
    const shown = writer.shown?.value;
    const theirs = key === 'mode' && !stream ? (shown === undefined ? undefined : recordTheirs(recordSay(change.apply(shown)))) : theirsFor(key);
    void commit(`${prefix}${row.id}`, keys, change, useDefaultTitle(row.title), say, theirs, false);
  }

  async function custom(row: KeyRow, current: unknown) {
    const key = row.key as 'max_age_us' | 'max_bytes';
    const unit = key === 'max_age_us' ? DAY : GIGABYTE;
    const start = typeof current === 'number' && current > 0 ? Math.round(current / unit) : 0;
    const release = await turn(scope.signal);
    const amount = release ? await new Promise<number | null>((resolve) => { show({ kind: 'amount', key, title: row.title, start, resolve, release }); }) : null;
    show(null);
    if (amount !== null) choose(row, amount * unit);
    else endDraft(`${prefix}${row.id}`);
  }

  function amountChoices(key: 'max_age_us' | 'max_bytes', current: unknown): PopUpChoice[] {
    const list = key === 'max_age_us' ? KEEP_CHOICES : SIZE_CHOICES;
    const words = key === 'max_age_us' ? keepWords : sizeWords;
    const choices: PopUpChoice[] = list.map((value) => ({ value: String(value), label: words(value) }));
    if (typeof current === 'number' && !list.includes(current)) choices.push({ value: String(current), label: words(current) });
    choices.push('separator', { value: 'custom', label: 'Custom…' });
    return choices;
  }

  const locationChoices = $derived.by((): PopUpChoice[] => {
    const choices: PopUpChoice[] = [...mirror.locations].sort((a, b) => a[1].name.localeCompare(b[1].name))
      .map(([id, location]) => ({ value: id, label: location.name, ...(connected.get(id) === false ? { note: 'not connected' } : {}) }));
    return choices;
  });

  // --- Number fields: saved on Return or when they lose focus, within the UI's limits for new entries ---

  function secondsOf(value: unknown): string {
    return typeof value === 'number' ? String(Number((value / 1_000_000).toFixed(3))) : '';
  }

  function enter(row: KeyRow, input: HTMLInputElement, stored: unknown) {
    const key = row.key as 'pre_roll_us' | 'post_roll_us';
    const typed = entry(key, input.value, stored);
    if (typed.kind === 'keep') {
      input.value = secondsOf(stored);
      return;
    }
    if (typed.kind === 'refuse') {
      input.value = secondsOf(stored);
      lines[`${prefix}${row.id}`] = { line: { tone: 'bad', text: `${typed.words} This is still ${durationWords(stored)}.` } };
      return;
    }
    choose(row, typed.us);
  }

  // A value changed on another device while no edit is open shows at once; the field follows it.
  // The mirror's item, not the writer's (which isn't reactive): a page opened before the mirror had the item enables
  // its rows when it arrives, as the writer observes it.
  const disabled = $derived($connection.down || !itemOf(target, mirror));
  const presetChoices = $derived.by((): PopUpChoice[] => [
    { value: '', label: 'Defaults' },
    ...[...mirror.presets].sort((a, b) => a[1].value.name.localeCompare(b[1].value.name)).map(([id, item]) => ({ value: id, label: item.value.name })),
  ]);
  // The camera as the latest read found it (a 412's read, an apply's answer), when newer than the mirror's.
  const camera = $derived(target.kind === 'camera' ? values.cameras.get(target.id) ?? null : null);
</script>

{#snippet sourceLabel(resolved: Resolved, row: { readonly id: string; readonly title: string }, keys: readonly PolicyKey[], linked = false)}
  {@const words = sourceWords(target, resolved, presetName)}
  {#if words}
    {#if words.own}
      <span class="own" data-source="own">{words.text}</span>
      {#if !linked}<button type="button" class="use-default sw-link" disabled={disabled || busy !== null} onclick={() => useDefault(row, keys)} data-use-default={`${prefix}${row.id}`}>Use default</button>{/if}
    {:else}
      <span data-source={resolved.source === 'template' ? 'preset' : 'default'}>{words.text}</span>
    {/if}
  {/if}
{/snippet}

{#if !layers}
  <p class="quiet">Loading…</p>
{:else}
  {#if target.kind === 'camera' && !stream && camera}
    {@const value = camera.template_id ?? ''}
    <SettingsRow id="settings-from" title="Settings from" help="A preset sets several values at once. Anything set on this camera wins over it."
      line={lines['settings-from']?.line} onlineaction={() => lines['settings-from']?.retry?.()}>
      {#snippet control()}
        <PopUp name="settings-from" label="Settings from" {value} choices={presetChoices} {disabled} busy={busy !== null}
          shown={value ? 'A deleted preset' : 'Defaults'}
          onopen={() => startDraft('settings-from', [])} ondismiss={() => endDraft('settings-from')}
          onchoose={(id) => void commit('settings-from', [], presetChange(id === '' ? null : id) as Change<unknown>,
            id === '' ? `Change ${cameraName(target.id)} to follow the defaults?` : `Change ${cameraName(target.id)} to follow ${presetName(id)}?`,
            (item) => { const chosen = (item as Camera).template_id; return chosen ? presetName(chosen) : 'the defaults'; })} />
      {/snippet}
    </SettingsRow>
  {/if}

  {#if stream}
    {@const mode = resolve(layers, stream, 'mode')}
    <SettingsRow id={`${prefix}record`} title="Record" help={stream === 'main' ? 'The full-quality stream.' : 'The small stream the grid and timeline use.'}
      line={lines[`${prefix}record`]?.line} onlineaction={() => lines[`${prefix}record`]?.retry?.()}>
      {#snippet source()}{@render sourceLabel(mode, { id: 'record', title: 'Record' }, ['mode'])}{/snippet}
      {#snippet control()}
        <PopUp name={`${prefix}record`} label={`Record the ${stream} stream`} value={String(mode.value)} shown="Not set"
          choices={MODE_CHOICES.map((choice) => ({ value: choice.mode, label: choice.label }))} {disabled} busy={busy !== null}
          onopen={() => startDraft(`${prefix}record`, ['mode'])} ondismiss={() => endDraft(`${prefix}record`)}
          onchoose={(value) => void commit(`${prefix}record`, ['mode'], setChange<unknown>(target, streams, 'mode', value), '',
            sayer('mode', (each) => MODE_CHOICES.find((choice) => choice.mode === each)?.label.toLowerCase() ?? ''))} />
      {/snippet}
    </SettingsRow>
  {:else}
    {@const main = resolve(layers, 'main', 'mode')}
    {@const sub = resolve(layers, 'sub', 'mode')}
    {@const choice = recordChoice(main.value, sub.value)}
    {@const own = main.source === ownOrigin(target) ? main : sub.source === ownOrigin(target) ? sub : main}
    <SettingsRow id="record" title="Record"
      help={target.kind === 'defaults' ? 'The sub stream gives a timeline without gaps; the main stream keeps full detail around events.' : 'Main is the full-quality stream; sub is the small one the grid and timeline use.'}
      line={lines.record?.line} onlineaction={() => lines.record?.retry?.()}>
      {#snippet source()}{@render sourceLabel(own, { id: 'record', title: 'Record' }, ['mode'])}{/snippet}
      {#snippet control()}
        <PopUp name="record" label="Record" value={choice?.id ?? ''} shown="Not set" {disabled} busy={busy !== null}
          onopen={() => startDraft('record', ['mode'])} ondismiss={() => endDraft('record')}
          choices={[...RECORD_CHOICES.filter((each) => each.common).map((each) => ({ value: each.id, label: each.label })), 'separator',
            ...RECORD_CHOICES.filter((each) => !each.common).map((each) => ({ value: each.id, label: each.label }))]}
          onchoose={(id) => {
            const picked = RECORD_CHOICES.find((each) => each.id === id);
            if (picked) void commit('record', ['mode'], recordChange<unknown>(target, picked), '', recordSay, recordTheirs(picked.label.toLowerCase()));
          }} />
      {/snippet}
    </SettingsRow>
  {/if}

  {#each keyRows as row (row.key)}
    {@const current = valueOf(row.key)}
    {@const id = `${prefix}${row.id}`}
    {#if current && current.differs && streamsHref}
      <SettingsRow {id} title={row.title} help={row.help} href={streamsHref}>
        {#snippet source()}{@render sourceLabel(current.source, row, [row.key], true)}{/snippet}
        {#snippet control()}
          <span class="value" data-row-value={id}>{wordsFor(row.key)(current.value)}<span class="differs" data-sub-differs={id}>Main stream; sub differs</span></span>
        {/snippet}
      </SettingsRow>
      <!-- The row is a link: its line (and its Change to… or Try Again) goes under it, never inside it. -->
      {#if lines[id]}<div class="linked-line" data-linked-line={id}><LineUnder line={lines[id].line} onaction={() => lines[id]?.retry?.()} /></div>{/if}
    {:else if current}
      {@const every = row.key === 'timed_stills' ? timedStillsEvery(current.value) : 0}
      {@const rowHelp = row.key === 'timed_stills' ? timedStillsHelp(every, target.kind !== 'camera', timedStillsSizeEstimate) : row.help}
      <SettingsRow {id} title={row.title} help={rowHelp} line={lines[id]?.line} onlineaction={() => lines[id]?.retry?.()}>
        {#snippet detail()}
          {#if row.key === 'timed_stills' && timedStillsFigures}
            <span class="figures" data-timed-stills-figures>
              {#if timedStillsFigures.stored}<span data-timed-stills-stored>{timedStillsFigures.stored}</span>{/if}
              {#if timedStillsFigures.skipped}<span class="skipped" data-timed-stills-skipped>{timedStillsFigures.skipped}</span>{/if}
            </span>
          {/if}
        {/snippet}
        {#snippet source()}{@render sourceLabel(current.source, row, [row.key])}{/snippet}
        {#snippet control()}
          {#if row.key === 'timed_stills'}
            <PopUp name={id} label={row.title} value={String(every)} shown={timedStillsWords(every)}
              choices={timedStillsChoices(every)} {disabled} busy={busy !== null}
              onopen={() => startDraft(id, ['timed_stills'])} ondismiss={() => endDraft(id)}
              onchoose={(value) => choose(row, { every_s: Number(value) })} />
          {:else if row.key === 'pre_roll_us' || row.key === 'post_roll_us'}
            <span class="seconds">
              {#key unmade[id]}
              <input type="number" min="0" step="1" inputmode="decimal" value={secondsOf(current.value)} disabled={disabled || busy !== null}
                aria-label={`${row.title}, in seconds`} data-seconds={id} data-settings-autosave
                onfocus={() => startDraft(id, [row.key])} onblur={() => endDraft(id)}
                onchange={(event) => enter(row, event.currentTarget, current.value)}
                onkeydown={(event) => { if (event.key === 'Enter') event.currentTarget.blur(); }} />
              {/key}
              <span class="unit">s</span>
            </span>
          {:else if row.key === 'max_age_us' || row.key === 'max_bytes'}
            {@const key = row.key}
            <PopUp name={id} label={row.title} value={String(current.value)} shown={wordsFor(key)(current.value)}
              choices={amountChoices(key, current.value)} {disabled} busy={busy !== null}
              onopen={() => startDraft(id, [key])} ondismiss={() => endDraft(id)}
              onchoose={(value) => (value === 'custom' ? void custom(row, current.value) : choose(row, Number(value)))} />
          {:else}
            <PopUp name={id} label={row.title} value={typeof current.value === 'string' ? current.value : ''} shown={locationName(current.value)}
              choices={locationChoices} {disabled} busy={busy !== null} onchoose={(value) => choose(row, value)}
              onopen={() => startDraft(id, [row.key])} ondismiss={() => endDraft(id)} />
          {/if}
        {/snippet}
      </SettingsRow>
    {/if}
  {/each}

  {#if !stream && streamsHref}
    <SettingsRow id="streams" title="Main and sub stream separately" help="Each stream with its own mode, times, limits and drive." href={streamsHref} />
  {/if}
{/if}

{#if sheet?.kind === 'confirm'}
  {@const open = sheet}
  <ConfirmSheet title={open.title} confirm={open.button} onconfirm={() => answer(true)} oncancel={() => answer(false)} name="ask-first">
    {#each open.text as text, index (index)}<p>{text}</p>{/each}
  </ConfirmSheet>
{:else if sheet?.kind === 'retention'}
  {@const open = sheet}
  <RetentionSheet title={open.title} preview={open.preview} again={open.again} busy={open.working} {timeZone} {cameraName}
    single={target.kind === 'camera'} onconfirm={confirmRetention} oncancel={cancelRetention} />
{:else if sheet?.kind === 'amount'}
  {@const open = sheet}
  <AmountSheet title={open.title} unit={open.key === 'max_age_us' ? 'days' : 'GB'}
    help={open.key === 'max_age_us' ? 'Keep footage for this many days.' : 'Use at most this much for each stream.'}
    start={open.start} onset={(amount) => open.resolve(amount)} onclose={() => open.resolve(null)} />
{/if}

<style>
  .quiet {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .own {
    color: var(--sw-accent);
  }

  .own::before {
    content: '';
    display: inline-block;
    width: 6px;
    height: 6px;
    margin-right: 5px;
    border-radius: 50%;
    background: var(--sw-accent);
    vertical-align: 1px;
  }

  .use-default {
    margin-left: var(--sw-3);
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-text-2);
    font: inherit;
    text-decoration: underline;
    text-underline-offset: 2px;
    cursor: pointer;
  }

  .use-default:not(:disabled):is(:hover, :focus-visible) {
    color: var(--sw-text);
  }

  .use-default:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .value {
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    font-size: var(--sw-size-caption);
    color: var(--sw-text);
  }

  .linked-line {
    padding: 0 var(--sw-6) 10px;
  }

  /* The line stands between its row and the next, which keeps its hairline. */
  .linked-line + :global(.row) {
    border-top: 1px solid var(--sw-hairline);
  }

  .differs {
    font-size: 11.5px;
    color: var(--sw-slow);
  }

  .figures {
    display: flex;
    flex-wrap: wrap;
    gap: 2px var(--sw-4);
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-3);
  }

  .skipped {
    color: var(--sw-slow);
  }

  .seconds {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
  }

  .seconds input {
    width: 72px;
    min-height: 30px;
    padding: 0 var(--sw-3);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-caption);
    text-align: right;
  }

  .seconds input:disabled {
    opacity: 0.5;
  }

  .unit {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  @media (max-width: 699px) {
    .value {
      align-items: flex-start;
    }
  }

  @media (pointer: coarse) {
    .seconds input,
    .use-default {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
