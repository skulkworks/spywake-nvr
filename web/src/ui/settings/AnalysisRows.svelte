<!--
  The Events rows: Detect people, vehicles and animals; on a camera's page Who detects
  (Spywake or the camera itself, whose own row of what it reports is further down); How often to look (the
  four plain choices, and the current one when it is another); Stills; Starts a recording (what does: the classes and
  plain motion); Plain motion sends notifications; Advanced detection ›. On a camera's page each row says where its value comes from (`view`'s
  sources); on Detection they are the defaults, with no source. Each control saves at once through the page's writer
  (`onset`), and the line of its last write goes under it.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import type { CameraAnalysisValues, EffectiveAnalysis } from '../../lib/sw/api';
  import {
    CADENCES, scheduleChoices, sourceOf, stillsChoice, STILLS_KEYS, stillsPatch, stillsPerDay, stillsSourceLine, stillsWords, type StillsChoice,
  } from './detection';
  import type { RowLine } from './lines';
  import { byCamera, DETECTED_BY } from './own-detection';
  import RecordPicker from './RecordPicker.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import SourceLabel from './SourceLabel.svelte';
  import './notifications.css';

  let { values, view = null, dim = false, each = false, lines, onset, onusedefault, onlineaction, onstart = () => {}, onend = () => {}, advanced, detectedBy = null, extra }: {
    values: CameraAnalysisValues;
    /** A camera's effective view, for each row's source; null on Detection's defaults. */
    view?: EffectiveAnalysis | null;
    dim?: boolean;
    /** Detection's defaults: the space a day is for each camera. */
    each?: boolean;
    lines: ReadonlyMap<string, RowLine>;
    /** Saves a row's change; may settle with the save. */
    onset: (row: string, patch: Record<string, unknown>) => unknown;
    onusedefault: (row: string, keys: readonly string[]) => void;
    onlineaction: (row: string) => void;
    /** An edit of the row starts (its control focused, its pop-up opened) or is left without a change. */
    onstart?: (row: string) => void;
    onend?: (row: string) => void;
    advanced: string;
    /** A camera's Who detects row, on a server that has it: whether The camera can be chosen, and the row's line. */
    detectedBy?: { readonly possible: boolean; readonly line: RowLine | null } | null;
    /** Extra camera-only rows placed before Advanced detection. */
    extra?: Snippet;
  } = $props();

  const stills = $derived(stillsChoice(values));
  const stillsHelp = $derived.by(() => {
    const space = stills !== 'off' ? ` ${stillsPerDay(stills)}${each ? ' for each camera' : ''}.` : '';
    // Where each part comes from, with the 2 s line and the day's estimate beside it while stills are on.
    const mixed = view ? stillsSourceLine(view) : null;
    if (mixed) return stills === 'off' ? mixed : `${mixed} Also every 2 s while something happens.${space}`;
    return `Small pictures for the timeline between events; every 2 s while something happens.${space}`;
  });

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

  function chooseStills(to: StillsChoice) {
    if (to === stills) return;
    onset('stills', stillsPatch(to));
  }
</script>

{#snippet own(row: string, keys: readonly string[], all = false)}
  {#if view}
    {@const from = sourceOf(view, keys)}
    <!-- Stills and Starts a recording remove both their keys as one change (all), whichever the camera holds now,
      so an override of either made elsewhere is reviewed. -->
    <SourceLabel source={from} onusedefault={() => onusedefault(row, from.kind === 'own' ? (all ? keys : from.keys) : [])} />
  {/if}
{/snippet}
{#snippet fromDetect()}{@render own('detect', ['enabled'])}{/snippet}
{#snippet fromDetectedBy()}{@render own('detected-by', ['detected_by'])}{/snippet}
<!-- What is no trouble goes without a warning's sign. -->
{#snippet detectedByNow()}<span class="by-now" data-detected-by-now>{detectedBy?.line?.text}</span>{/snippet}
{#snippet fromSchedule()}{@render own('schedule', ['schedule'])}{/snippet}
{#snippet fromStills()}{@render own('stills', STILLS_KEYS, true)}{/snippet}
{#snippet fromStarts()}{@render own('records', ['record_classes', 'motion_records'], true)}{/snippet}
{#snippet fromNotifies()}{@render own('motion-notifies', ['motion_notifies'])}{/snippet}

<SettingsRow id="detect" title="Detect people, vehicles and animals" help={view ? 'Turn off to keep recording without looking for events.' : undefined}
  {dim} line={lines.get('detect')} onlineaction={() => onlineaction('detect')} source={view ? fromDetect : undefined}>
  {#snippet control()}
    <label class="nf-switch-hit">
      <input type="checkbox" role="switch" class="nf-switch" aria-label="Detect people, vehicles and animals" checked={values.enabled}
        onchange={(event) => onset('detect', { enabled: event.currentTarget.checked })} {...editing('detect')} data-analysis-control="enabled" />
    </label>
  {/snippet}
</SettingsRow>

{#if detectedBy}
  <SettingsRow id="detected-by" title="Who detects" help="Some cameras find people and vehicles themselves. Spywake can use what they find and leave its own detector out of it. Zones, alerts and events work the same."
    dim={!values.enabled} line={lines.get('detected-by') ?? (values.enabled && detectedBy.line?.tone !== 'info' ? detectedBy.line : null)} detail={values.enabled && detectedBy.line?.tone === 'info' ? detectedByNow : undefined} onlineaction={() => onlineaction('detected-by')} source={view ? fromDetectedBy : undefined}>
    {#snippet control()}
      <select class="nf-select" aria-label="Who detects" value={byCamera(values) ? 'camera' : 'spywake'}
        onchange={(event) => onset('detected-by', { detected_by: event.currentTarget.value })} {...editing('detected-by')} data-analysis-control="detected_by">
        {#each DETECTED_BY as by (by.value)}
          <option value={by.value} disabled={by.value === 'camera' && !detectedBy.possible && !byCamera(values)}>{by.label}</option>
        {/each}
      </select>
    {/snippet}
  </SettingsRow>
{/if}

{#if !detectedBy || !byCamera(values)}
<SettingsRow id="schedule" title="How often to look" help="More often finds fast things sooner and uses more of the server’s computer." {dim}
  line={lines.get('schedule')} onlineaction={() => onlineaction('schedule')} source={view ? fromSchedule : undefined}>
  {#snippet control()}
    <select class="nf-select" aria-label="How often to look" value={values.schedule}
      onchange={(event) => onset('schedule', { schedule: event.currentTarget.value })} {...editing('schedule')} data-analysis-control="schedule">
      {#each scheduleChoices(values.schedule) as choice (choice.value)}<option value={choice.value}>{choice.label}</option>{/each}
    </select>
  {/snippet}
</SettingsRow>
{/if}

<SettingsRow id="stills" title="Stills" help={stillsHelp} {dim} line={lines.get('stills')} onlineaction={() => onlineaction('stills')} source={view ? fromStills : undefined}>
  {#snippet control()}
    <select class="nf-select" aria-label="Stills" value={String(stills)} onchange={(event) => {
      const raw = event.currentTarget.value;
      chooseStills(raw === 'off' ? 'off' : Number(raw));
    }} {...editing('stills')} data-analysis-control="stills">
      <option value="off">Off</option>
      {#each CADENCES as every (every)}<option value={String(every)}>{stillsWords(every)}</option>{/each}
      {#if stills !== 'off' && !(CADENCES as readonly number[]).includes(stills)}<option value={String(stills)}>{stillsWords(stills)}</option>{/if}
    </select>
  {/snippet}
</SettingsRow>

<SettingsRow id="records" title="Starts a recording" help="What makes a recording start, where a stream records around events." {dim}
  line={lines.get('records')} onlineaction={() => onlineaction('records')} source={view ? fromStarts : undefined}>
  {#snippet control()}
    <RecordPicker record={values.record_classes} motion={values.motion_records} onpress={(patch) => onset('records', patch)}
      onopen={() => onstart('records')} onclose={() => onend('records')} />
  {/snippet}
</SettingsRow>

<SettingsRow id="motion-notifies" title="Plain motion sends notifications" help="To the notification rules for plain motion." {dim}
  line={lines.get('motion-notifies')} onlineaction={() => onlineaction('motion-notifies')} source={view ? fromNotifies : undefined}>
  {#snippet control()}
    <label class="nf-switch-hit">
      <input type="checkbox" role="switch" class="nf-switch" aria-label="Plain motion sends notifications" checked={values.motion_notifies}
        onchange={(event) => onset('motion-notifies', { motion_notifies: event.currentTarget.checked })} {...editing('motion-notifies')} data-analysis-control="motion_notifies" />
    </label>
  {/snippet}
</SettingsRow>

{#if extra}{@render extra()}{/if}

<SettingsRow id="advanced" title="Advanced detection" help="Stream analysed, picture proportions, burned-in clock and name, overlapping boxes." href={advanced} {dim} />

<style>
  .by-now {
    display: block;
    margin-top: var(--sw-2);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }
</style>
