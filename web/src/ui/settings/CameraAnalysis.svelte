<!--
  A camera's detection values: its Events group on the camera's page, or its
  Advanced detection rows on their own page (`advanced`). Each row shows the camera's effective value with where it
  comes from: "Default", or "Own value" with Use default, which removes the camera's own value. A change makes an own
  value. Everything is read from the admin mirror (the installation's analysis item and the camera's own values,
  resolved as the server's effective view resolves them); writes go through the shared analysis adapter against the
  camera's own-values item, with the stills opt-in when the server has it.
-->
<script lang="ts">
  import { get } from 'svelte/store';
  import type { CameraAnalysis as Own, CameraAnalysisValues as Values } from '../../lib/sw/api';
  import { itemIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import AdvancedRows from './AdvancedRows.svelte';
  import { AnalysisEditor, reviewWords, type Figures, type PendingReview } from './analysis-editor';
  import { cameraAnalysisAdapter, ownChange, resolveEffective, rowFigures, useDefaultChange } from './analysis-writes';
  import AnalysisRows from './AnalysisRows.svelte';
  import CameraEventsRow from './CameraEventsRow.svelte';
  import { recordDepends, ROW_KEYS, rowKeys, rowTitle, valueWords } from './detection';
  import { ItemWriter, type EngineContext, type Item } from './engine';
  import type { RowLine } from './lines';
  import { byCamera, CAMERA_DETECTION, canDetectItself, ownDetectionLine } from './own-detection';
  import RowReview from './RowReview.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import { TRIALS_CAPABILITY } from './try-day';

  let { cameraId, context, advanced = false, canWrite }: {
    cameraId: string;
    /** The page's engine context (its scope): a write still out when the page goes is never sent. */
    context: EngineContext;
    /** The Advanced detection page's rows, in place of the Events group. */
    advanced?: boolean;
    /** Whether a write may go out now (Settings' `canWrite`). */
    canWrite: () => boolean;
  } = $props();

  const session = useSession();
  const { entries, recorder, catalog, health } = session;

  const analysis = $derived(itemIn($entries, 'analysis'));
  const mirroredOwn = $derived(itemIn($entries, 'camera_analysis', cameraId));

  // One writer for this camera's own values while the page is open (the page is made again for another camera).
  // svelte-ignore state_referenced_locally
  const id = cameraId;
  /** The version of the defaults the rows inherit from: an edit's figures hold only for it. */
  const versions = () => ({ analysis: itemIn(get(entries), 'analysis')?.version ?? 0 });
  const adapter = cameraAnalysisAdapter(session.client, id, () => itemIn(get(entries), 'camera_analysis', id), versions, get(session.catalog)?.find((camera) => camera.id === id)?.name);
  // svelte-ignore state_referenced_locally
  const writer = new ItemWriter<Own>(adapter, context, itemIn(get(entries), 'camera_analysis', id));

  let lines = $state.raw<ReadonlyMap<string, RowLine>>(new Map());
  let shownOwn = $state.raw<Item<Own> | null>(writer.shown);
  /** The review open now (a row's Review Changes), with the item it kept. */
  let reviewing = $state.raw<PendingReview<Own> | null>(null);
  // svelte-ignore state_referenced_locally
  const editor = new AnalysisEditor(writer, canWrite, (next) => {
    lines = next;
    shownOwn = writer.shown;
  }, (review) => { reviewing = review; }, () => context.lifetime?.().signal ?? new AbortController().signal);
  /** The review closed: Use Yours makes the change again on the item it showed; Cancel keeps what is there. */
  function closeReview(use: boolean) {
    const review = reviewing;
    reviewing = null;
    if (!review) return;
    if (use) void editor.take(review.row);
    else editor.keep(review.row);
  }
  $effect(() => {
    if (mirroredOwn) writer.observe(mirroredOwn);
    shownOwn = writer.shown;
  });

  /** What the rows show: the camera's own values (with this page's writes still out) over the defaults. */
  const view = $derived(analysis && shownOwn ? resolveEffective(cameraId, analysis, shownOwn) : null);
  /** The camera detects by itself: the server's detector, and whether there is one, has nothing to do with it. */
  const own = $derived(!!view && byCamera(view.values));
  const noModel = $derived(!!analysis && !own && !(analysis.value.models ?? []).length);
  /** Who detects, on a server that can leave it to the camera. */
  const detectedBy = $derived.by(() => {
    if (!$recorder?.info.capabilities.includes(CAMERA_DETECTION)) return null;
    const detection = $health.get(cameraId)?.camera_detection;
    const now = { nowUs: session.serverNowUs(), zone: $recorder.info.timezone ?? 'UTC' };
    return { possible: canDetectItself(detection), line: ownDetectionLine(own, detection, now) };
  });

  /** A confidence is tried on this camera only. */
  const tryOn = $derived(!own && $recorder?.info.capabilities.includes(TRIALS_CAPABILITY)
    ? () => [{ id: cameraId, name: $catalog?.find((camera) => camera.id === cameraId)?.name ?? 'This camera' }] : null);

  /** A row's words for the camera's values, resolved on the defaults with `figures` over them (what a review read). */
  const sayWith = (row: string, figures: Readonly<Record<string, unknown>> = {}) => (own: Own, full = false) => {
    const defaults = itemIn(get(entries), 'analysis');
    if (!defaults) return '';
    const over = { version: 0, value: { ...defaults.value, defaults: { ...defaults.value.defaults, ...figures } as Values } };
    return valueWords(ROW_KEYS[row], resolveEffective(id, over, { version: 0, value: own }).values, full);
  };
  const say = (row: string) => sayWith(row);
  /** The keys a row's value is made of (both stills keys for Stills, with the cadence; both of Starts a recording). */
  const keysOf = (row: string) => rowKeys(row);
  /** What a row follows of the defaults for `keys`: as the page shows them now, read again from the server, and its words with them. */
  function follows(row: string, keys: readonly string[]): Figures<Own> | null {
    const defaults = itemIn(get(entries), 'analysis');
    if (!defaults) return null;
    const pick = (values: Values) => rowFigures(values, {}, keys);
    return {
      shown: pick(defaults.value.defaults),
      read: async (signal) => {
        const read = await session.client.analysis(signal);
        return read.ok ? { ...read, value: pick(read.value.value.defaults) } : read;
      },
      say: (figures) => sayWith(row, figures as Record<string, unknown>),
    };
  }
  /**
   * A row's edit starts: its baseline is the camera's values now, and what the row inherits of the
   * defaults is recorded with their version. Before it is sent, a default it inherits that moved meanwhile is a conflict.
   */
  function startEdit(row: string) {
    const defaults = itemIn(get(entries), 'analysis');
    if (!defaults || !writer.item) return;
    const baseline = writer.begin();
    const own = baseline.seen ?? baseline.value;
    const figures = follows(row, keysOf(row).filter((key) => !Object.hasOwn(own, key)));
    editor.start(row, { baseline, ...(figures ? { figures: { ...figures, deps: { analysis: defaults.version } } } : {}) });
  }
  /** Saves a row's change; settles with the save (the Starts a recording picker waits for it). */
  function set(row: string, patch: Record<string, unknown>) {
    return editor.save(row, ownChange(patch, row === 'records' ? recordDepends(patch) : []), say(row));
  }
  /**
   * Use default on a row: the camera's own values for it go. A Stills row's reset adopts the defaults' switch and
   * cadence, and a Starts a recording row's their list and plain motion, which are read from the server before it is
   * sent.
   */
  function useDefault(row: string, keys: readonly string[]) {
    if (!keys.length) return;
    const adopt = row === 'stills' || row === 'records' ? follows(row, keysOf(row)) : null;
    void editor.save(row, useDefaultChange(keys), say(row), undefined, adopt ?? undefined);
  }
</script>

{#if view}
  {#if advanced}
    <SettingsGroup name="advanced-detection" footnote="Detection on this camera restarts when the stream analysed or the picture proportions change.">
      <AdvancedRows values={view.values} {view} {lines} dim={noModel} {tryOn} onset={set} onusedefault={useDefault} onlineaction={(row) => editor.action(row)}
        onstart={startEdit} onend={(row) => editor.end(row)} />
    </SettingsGroup>
  {:else}
    <SettingsGroup title="Events" name="events">
      <AnalysisRows values={view.values} {view} {lines} dim={noModel} onset={set} onusedefault={useDefault}
        onlineaction={(row) => editor.action(row)} onstart={startEdit} onend={(row) => editor.end(row)}
        advanced="/settings/cameras/{cameraId}/detection" {detectedBy}>
        {#snippet extra()}
          <CameraEventsRow {cameraId} {context} {canWrite} />
        {/snippet}
      </AnalysisRows>
    </SettingsGroup>
  {/if}
{:else if !advanced}
  <SettingsGroup title="Events" name="events">
    <CameraEventsRow {cameraId} {context} {canWrite} />
  </SettingsGroup>
{/if}

{#if reviewing}
  {@const review = reviewing}
  {@const [nowWords, yoursWords] = reviewWords(review)}
  <RowReview row={review.row} title={rowTitle(review.row)} now={nowWords} yours={yoursWords}
    onuse={() => closeReview(true)} onkeep={() => closeReview(false)} />
{/if}
