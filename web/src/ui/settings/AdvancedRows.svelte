<!--
  Advanced detection: how often to look with every schedule, the stream analysed, the
  picture's proportions, ignoring the camera's clock and name, whether they sit at the same place on both streams, and
  the two thresholds for overlapping boxes. A change of the stream analysed or the proportions restarts detection, which
  each of those rows says inline (no sheet). On a camera's page each row says where its value comes from.
  Try Another… on the two confidences (`tryOn`, analysis.trials.v1) opens a sheet that looks at a value on a day that
  has been before it is saved (`TryConfidence`).
-->
<script lang="ts">
  import type { CameraAnalysisValues, EffectiveAnalysis } from '../../lib/sw/api';
  import { ASPECT_RANGE, aspectChoices, aspectOf, aspectValid, DETAIL_TILES, detailTiles, detailTilesLabel, percentRange, percentText, percentValue, scheduleChoices, sourceOf, THRESHOLD_RANGE, thresholdOf, type Threshold } from './detection';
  import type { RowLine } from './lines';
  import { byCamera } from './own-detection';
  import SettingsRow from './SettingsRow.svelte';
  import SourceLabel from './SourceLabel.svelte';
  import TryConfidence from './TryConfidence.svelte';
  import './notifications.css';

  let { values, view = null, dim = false, lines, onset, onusedefault, onlineaction, tryOn = null, onstart = () => {}, onend = () => {} }: {
    values: CameraAnalysisValues;
    /** A camera's effective view, for each row's source; null on Detection's defaults. */
    view?: EffectiveAnalysis | null;
    dim?: boolean;
    lines: ReadonlyMap<string, RowLine>;
    onset: (row: string, patch: Record<string, unknown>) => void;
    onusedefault: (row: string, keys: readonly string[]) => void;
    onlineaction: (row: string) => void;
    /** The cameras a confidence can be tried on; null when the server can't try one. */
    tryOn?: ((key: 'min_confidence' | 'strong_confidence') => readonly { readonly id: string; readonly name: string }[]) | null;
    /** An edit of the row starts (its control focused, its pop-up opened) or is left without a change. */
    onstart?: (row: string) => void;
    onend?: (row: string) => void;
  } = $props();

  /** What a change of the stream analysed or the proportions does, said before it is made. */
  const restart: RowLine = $derived({
    tone: 'info',
    text: view ? 'Detection on this camera restarts when you change this.' : 'Detection restarts on every camera that follows the defaults when you change this.',
  });

  /** Said under Stream analysed while the close-up looks decide it. */
  const closeUp: RowLine = { tone: 'info', text: 'Looking closer for small things uses the main stream, whatever is chosen here.' };

  /** Keys that open a select's pop-up or change a control's value. */
  const OPENING_KEYS = new Set([' ', 'Enter', 'ArrowDown', 'ArrowUp']);
  /**
   * The handlers that start and end a row's edit, for its control: focus, a pointer or a key that opens it starts one
   * from what the row shows then; Escape (a pop-up closed without a choice) and leaving it end it.
   */
  const editing = (row: string) => ({
    onfocus: () => onstart(row),
    onpointerdown: () => onstart(row),
    onkeydown: (event: KeyboardEvent) => {
      if (event.key === 'Escape') onend(row);
      else if (OPENING_KEYS.has(event.key)) onstart(row);
    },
    onblur: () => onend(row),
  });

  /**
   * A threshold being typed: what the field showed when it was focused, kept while the mirror moves, so the field
   * shows what the person started from until they leave it.
   */
  let typing = $state<Partial<Record<Threshold, string>>>({});

  function startThreshold(row: string, key: Threshold) {
    typing[key] = percentText(thresholdOf(values, key));
    onstart(row);
  }
  /** A threshold typed out of range or with more than two decimals: said under its row, nothing sent. */
  let thresholdError = $state<Partial<Record<Threshold, RowLine>>>({});
  function setThreshold(row: string, key: Threshold, input: HTMLInputElement) {
    const [low, high] = THRESHOLD_RANGE[key];
    const from = typing[key] ?? percentText(thresholdOf(values, key));
    const value = percentValue(input.value, low, high);
    if (value === null) {
      thresholdError[key] = { tone: 'bad', text: percentRange(low, high) };
      input.value = from;
      onend(row);
      return;
    }
    delete thresholdError[key];
    if (percentText(value) === from) {
      onend(row);
      return;
    }
    onset(row, { [key]: value });
  }
  function leaveThreshold(row: string, key: Threshold) {
    delete typing[key];
    onend(row);
  }

  const ROW_OF = { min_confidence: 'min-confidence', strong_confidence: 'strong-confidence' } as const;
  let trying = $state<keyof typeof ROW_OF | null>(null);
  /** The sheet's value is an edit of the row, from what the row shows as the sheet opens. */
  function openTry(key: keyof typeof ROW_OF) {
    delete thresholdError[key];
    onstart(ROW_OF[key]);
    trying = key;
  }
  function closeTry() {
    if (trying) onend(ROW_OF[trying]);
    trying = null;
  }
  function saveTried(value: number) {
    const key = trying;
    trying = null;
    if (key) onset(ROW_OF[key], { [key]: value });
  }

  /**
   * Other proportions: Other… in the menu opens a field that takes any W:H with each side from 1 to
   * 64, as the server does; anything else says so under the row and sends nothing.
   */
  let otherAspect = $state(false);
  let aspectError = $state<RowLine | null>(null);
  function chooseAspect(choice: string) {
    aspectError = null;
    if (choice === 'other') {
      otherAspect = true;
      return;
    }
    otherAspect = false;
    onset('aspect', { display_aspect: choice });
  }
  function setOtherAspect(input: HTMLInputElement) {
    // An edit that ended (Escape, or a choice in the menu) commits nothing: removing a focused field can fire its
    // change event after Escape (Chrome), and that must not save.
    if (!otherAspect) return;
    const text = input.value.trim();
    if (!aspectValid(text)) {
      aspectError = { tone: 'bad', text: ASPECT_RANGE };
      return;
    }
    aspectError = null;
    otherAspect = false;
    if (text !== aspectOf(values)) onset('aspect', { display_aspect: text });
  }
  function otherAspectKey(event: KeyboardEvent & { currentTarget: HTMLInputElement }) {
    if (event.key === 'Enter') {
      event.preventDefault();
      setOtherAspect(event.currentTarget);
    } else if (event.key === 'Escape') {
      event.preventDefault();
      // The edit ends before the field goes, so its change and blur find nothing to commit.
      otherAspect = false;
      aspectError = null;
      onend('aspect');
    }
  }
</script>

{#snippet own(row: string, keys: readonly string[])}
  {#if view}
    {@const from = sourceOf(view, keys)}
    <SourceLabel source={from} onusedefault={() => onusedefault(row, from.kind === 'own' ? from.keys : [])} />
  {/if}
{/snippet}
{#snippet fromSchedule()}{@render own('schedule-all', ['schedule'])}{/snippet}
{#snippet fromSource()}{@render own('source', ['source'])}{/snippet}
{#snippet fromDetail()}{@render own('detail-tiles', ['detail_tiles'])}{/snippet}
{#snippet fromAspect()}{@render own('aspect', ['display_aspect'])}{/snippet}
{#snippet fromMask()}{@render own('mask-overlays', ['mask_overlays'])}{/snippet}
{#snippet fromView()}{@render own('overlay-view', ['overlay_view'])}{/snippet}
{#snippet fromIou()}{@render own('duplicate-iou', ['duplicate_iou'])}{/snippet}
{#snippet fromContained()}{@render own('duplicate-contained', ['duplicate_contained'])}{/snippet}
{#snippet fromMinConfidence()}{@render own('min-confidence', ['min_confidence'])}{/snippet}
{#snippet tryMin()}<button type="button" class="nf-link try" onclick={() => openTry('min_confidence')} data-try-another="min_confidence">Try Another…</button>{/snippet}
{#snippet tryStrong()}<button type="button" class="nf-link try" onclick={() => openTry('strong_confidence')} data-try-another="strong_confidence">Try Another…</button>{/snippet}
{#snippet fromStrongConfidence()}{@render own('strong-confidence', ['strong_confidence'])}{/snippet}

<!-- A camera that detects by itself isn't looked at on a schedule, nor any closer. -->
{#if !view || !byCamera(values)}
<SettingsRow id="schedule-all" title="How often to look" help="Every schedule the server has, the four usual ones and three between them." {dim}
  line={lines.get('schedule-all')} onlineaction={() => onlineaction('schedule-all')} source={view ? fromSchedule : undefined}>
  {#snippet control()}
    <select class="nf-select" aria-label="How often to look" value={values.schedule}
      onchange={(event) => onset('schedule-all', { schedule: event.currentTarget.value })} {...editing('schedule-all')} data-analysis-control="schedule">
      {#each scheduleChoices(values.schedule, true) as choice (choice.value)}<option value={choice.value}>{choice.label}</option>{/each}
    </select>
  {/snippet}
</SettingsRow>
{/if}

<SettingsRow id="source" title="Stream analysed" help="The sub stream is smaller and cheaper to look at; the main stream shows more detail." {dim}
  line={lines.get('source') ?? (detailTiles(values) > 0 && !(view && byCamera(values)) ? closeUp : restart)} onlineaction={() => onlineaction('source')} source={view ? fromSource : undefined}>
  {#snippet control()}
    <select class="nf-select" aria-label="Stream analysed" value={values.source}
      onchange={(event) => onset('source', { source: event.currentTarget.value })} {...editing('source')} data-analysis-control="source">
      <option value="sub">Sub stream</option>
      <option value="main">Main stream</option>
    </select>
  {/snippet}
</SettingsRow>

{#if !view || !byCamera(values)}
<SettingsRow id="detail-tiles" title="Look closer for small things" help="Each look also checks up to this many parts of the main stream at full size, to find small or distant people, vehicles and animals. Each close-up costs as much detector work as looking at the whole picture, so 4 can make this camera five times the work, and the full main stream is decoded. Turn it on only for the cameras that need it." {dim}
  line={lines.get('detail-tiles') ?? restart} onlineaction={() => onlineaction('detail-tiles')} source={view ? fromDetail : undefined}>
  {#snippet control()}
    <select class="nf-select" aria-label="Look closer for small things" value={String(detailTiles(values))}
      onchange={(event) => onset('detail-tiles', { detail_tiles: Number(event.currentTarget.value) })} {...editing('detail-tiles')} data-analysis-control="detail_tiles">
      {#each DETAIL_TILES as count (count)}<option value={String(count)}>{detailTilesLabel(count)}</option>{/each}
    </select>
  {/snippet}
</SettingsRow>
{/if}

<SettingsRow id="aspect" title="Picture proportions" help="For a camera whose stream says one shape and shows another: the proportions the picture really has." {dim}
  line={aspectError ?? lines.get('aspect') ?? restart} onlineaction={() => onlineaction('aspect')} source={view ? fromAspect : undefined}>
  {#snippet control()}
    <span class="aspect">
      {#if otherAspect}
        <!-- svelte-ignore a11y_autofocus -->
        <input class="nf-field" type="text" inputmode="numeric" placeholder="W:H" aria-label="Other proportions, as W:H" autofocus
          onfocus={() => onstart('aspect')} onblur={() => onend('aspect')} onkeydown={otherAspectKey}
          onchange={(event) => setOtherAspect(event.currentTarget)} data-aspect-other data-settings-autosave />
      {/if}
      <select class="nf-select" aria-label="Picture proportions" value={otherAspect ? 'other' : aspectOf(values)}
        onchange={(event) => chooseAspect(event.currentTarget.value)} {...editing('aspect')} data-analysis-control="display_aspect">
        {#each aspectChoices(aspectOf(values)) as aspect (aspect)}<option value={aspect}>{aspect}</option>{/each}
        <option value="other">Other…</option>
      </select>
    </span>
  {/snippet}
</SettingsRow>

<SettingsRow id="mask-overlays" title="Ignore the camera’s clock and name" help="The clock and name the camera writes on its picture never count as motion or as a thing seen." {dim}
  line={lines.get('mask-overlays')} onlineaction={() => onlineaction('mask-overlays')} source={view ? fromMask : undefined}>
  {#snippet control()}
    <label class="nf-switch-hit">
      <input type="checkbox" role="switch" class="nf-switch" aria-label="Ignore the camera’s clock and name" checked={values.mask_overlays}
        onchange={(event) => onset('mask-overlays', { mask_overlays: event.currentTarget.checked })} {...editing('mask-overlays')} data-analysis-control="mask_overlays" />
    </label>
  {/snippet}
</SettingsRow>

<SettingsRow id="overlay-view" title="Clock and name at the same place on both streams" help="Turn off when the main and sub streams put them in different places." {dim}
  line={lines.get('overlay-view')} onlineaction={() => onlineaction('overlay-view')} source={view ? fromView : undefined}>
  {#snippet control()}
    <label class="nf-switch-hit">
      <input type="checkbox" role="switch" class="nf-switch" aria-label="Clock and name at the same place on both streams" checked={values.overlay_view === 'same'}
        onchange={(event) => onset('overlay-view', { overlay_view: event.currentTarget.checked ? 'same' : 'separate' })} {...editing('overlay-view')} data-analysis-control="overlay_view" />
    </label>
  {/snippet}
</SettingsRow>

<SettingsRow id="duplicate-iou" title="Overlapping boxes" help="Two boxes of one kind are one thing when they overlap by at least this much. 50 to 100%." {dim}
  line={thresholdError.duplicate_iou ?? lines.get('duplicate-iou')} onlineaction={() => onlineaction('duplicate-iou')} source={view ? fromIou : undefined}>
  {#snippet control()}
    <span class="number">
      <input class="nf-field" type="number" inputmode="decimal" min="50" max="100" step="any" aria-label="Overlapping boxes, in percent"
        value={typing.duplicate_iou ?? percentText(values.duplicate_iou)} onfocus={() => startThreshold('duplicate-iou', 'duplicate_iou')}
        data-settings-autosave onblur={() => leaveThreshold('duplicate-iou', 'duplicate_iou')} onchange={(event) => setThreshold('duplicate-iou', 'duplicate_iou', event.currentTarget)}
        data-analysis-control="duplicate_iou" />%
    </span>
  {/snippet}
</SettingsRow>

<SettingsRow id="duplicate-contained" title="A box inside another" help="Two boxes of one kind are one thing when one lies inside the other by at least this much. 50 to 100%." {dim}
  line={thresholdError.duplicate_contained ?? lines.get('duplicate-contained')} onlineaction={() => onlineaction('duplicate-contained')} source={view ? fromContained : undefined}>
  {#snippet control()}
    <span class="number">
      <input class="nf-field" type="number" inputmode="decimal" min="50" max="100" step="any" aria-label="A box inside another, in percent"
        value={typing.duplicate_contained ?? percentText(values.duplicate_contained)} onfocus={() => startThreshold('duplicate-contained', 'duplicate_contained')}
        data-settings-autosave onblur={() => leaveThreshold('duplicate-contained', 'duplicate_contained')} onchange={(event) => setThreshold('duplicate-contained', 'duplicate_contained', event.currentTarget)}
        data-analysis-control="duplicate_contained" />%
    </span>
  {/snippet}
</SettingsRow>

<SettingsRow id="min-confidence" title="Minimum confidence" help="Detections scoring below this are ignored. Higher removes weak false boxes, and also distant or dark people." {dim} detail={tryOn ? tryMin : undefined}
  line={thresholdError.min_confidence ?? lines.get('min-confidence')} onlineaction={() => onlineaction('min-confidence')} source={view ? fromMinConfidence : undefined}>
  {#snippet control()}
    <span class="number">
      <input class="nf-field" type="number" inputmode="decimal" min="10" max="90" step="any" aria-label="Minimum confidence, in percent"
        value={typing.min_confidence ?? percentText(thresholdOf(values, 'min_confidence'))} onfocus={() => startThreshold('min-confidence', 'min_confidence')}
        data-settings-autosave onblur={() => leaveThreshold('min-confidence', 'min_confidence')} onchange={(event) => setThreshold('min-confidence', 'min_confidence', event.currentTarget)}
        data-analysis-control="min_confidence" />%
    </span>
  {/snippet}
</SettingsRow>

<SettingsRow id="strong-confidence" title="Confidence to start a box" help="A box appears only after the detector scores it this high three times. Higher removes false boxes that never score well, and also faint real ones." {dim} detail={tryOn ? tryStrong : undefined}
  line={thresholdError.strong_confidence ?? lines.get('strong-confidence')} onlineaction={() => onlineaction('strong-confidence')} source={view ? fromStrongConfidence : undefined}>
  {#snippet control()}
    <span class="number">
      <input class="nf-field" type="number" inputmode="decimal" min="15" max="95" step="any" aria-label="Confidence to start a box, in percent"
        value={typing.strong_confidence ?? percentText(thresholdOf(values, 'strong_confidence'))} onfocus={() => startThreshold('strong-confidence', 'strong_confidence')}
        data-settings-autosave onblur={() => leaveThreshold('strong-confidence', 'strong_confidence')} onchange={(event) => setThreshold('strong-confidence', 'strong_confidence', event.currentTarget)}
        data-analysis-control="strong_confidence" />%
    </span>
  {/snippet}
</SettingsRow>

{#if trying && tryOn}
  <TryConfidence which={trying} saved={thresholdOf(values, trying)} cameras={tryOn(trying)} choose={!view} onsave={saveTried} onclose={closeTry} />
{/if}

<style>
  .try {
    margin-top: var(--sw-2);
    font-size: var(--sw-size-caption);
  }

  @media (max-width: 699px), (pointer: coarse) {
    .try {
      min-height: var(--sw-hit-touch);
    }
  }

  .number {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .aspect {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .aspect input {
    width: 72px;
    min-height: 30px;
  }

  .number input {
    width: 64px;
    min-height: 30px;
    text-align: right;
  }
</style>
