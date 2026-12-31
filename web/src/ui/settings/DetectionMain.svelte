<!--
  Settings → Detection, at /settings/detection.

  - **Detector:** Model (the installed packages, each with its version and licence; changing it asks first, 4.7, since
    it ends the analysis run), Runs on (a choice, or with `analysis.detector_place` what the server says it runs on), and Now: Off, Starting, Waiting, Running, Slowed down or Behind (amber), Not needed (every camera detects by itself) or Unavailable (red),
    from the configuration, each camera's analysis health and whether the server offers analysis.
  - **For every camera:** the Events rows of a camera's page without sources: the defaults every camera follows unless
    it has its own value.
  - **Cameras with their own detection settings:** each with what it sets and Use Defaults, which asks first, listing
    each own value with the default it takes, and then removes the camera's own values. If those values, or the
    defaults they give way to, change while the sheet is open, the person reviews the new before and after.
  - **Look again at kept video** (`LookAgain.svelte`): offered once after the cameras got another model, and how one of
    several cameras stands.
  - With no package installed: "No detector is installed." with the command, and the camera rows dimmed.

  Everything is read from the admin mirror; every write goes through the shared analysis adapter (`analysis-writes.ts`)
  and the settings writer, in this page's own scope: leaving the page (for its Advanced detection too) ends its sheets and
  pending work, and a late answer acts on nothing.
-->
<script lang="ts">
  import { get } from 'svelte/store';
  import type { AnalysisSettings, CameraAnalysis as Own, CameraAnalysisValues as Defaults, Compute } from '../../lib/sw/api';
  import { itemIn, itemsIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import { AnalysisEditor, analysisLine, reviewWords, type PendingReview } from './analysis-editor';
  import {
    cameraAnalysisAdapter, computeChange, defaultsChange, modelChange, readAdopted, searchChange, useDefaultsChange,
  } from './analysis-writes';
  import AnalysisRows from './AnalysisRows.svelte';
  import CameraStill from './CameraStill.svelte';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import { chosenModel, computeOf, COMPUTES, detectorNow, effectiveModel, modelChoices, modelLine, modelName, modelValue, ownWords, recordDepends, resetWords, ROW_KEYS, rowTitle, runningModel, runsOn, unknownOverrides, valueWords } from './detection';
  import { analysisAvailableFor, analysisWriter, detectorNowOf } from './detection-item';
  import { ItemWriter, type Baseline, type Item } from './engine';
  import LookAgain from './LookAgain.svelte';
  import { CHANGED_WHILE_EDITING, FIGURES_UNCHECKED, type RowLine } from './lines';
  import { usePage } from './scope';
  import type { Section } from './sections';
  import RowLineView from './RowLine.svelte';
  import RowReview from './RowReview.svelte';
  import SectionPage from './SectionPage.svelte';
  import Segmented from './Segmented.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import { searchNow } from './search-state';
  import { statusFeedFor } from './storage-data';
  import { TRIALS_CAPABILITY } from './try-day';
  import TryModel from './TryModel.svelte';
  import './notifications.css';

  let { section }: { section: Section } = $props();

  const session = useSession();
  const settings = useSettings();
  const { entries, recorder, catalog, health, connection } = session;
  const mirrored = $derived(itemIn($entries, 'analysis'));

  // This page's scope: its writers and sheets end with it.
  const page = usePage();
  const context = () => page.current().context(settings.engine);
  const canWrite = () => settings.canWrite() && page.current().alive;

  // One writer for the installation's analysis settings while the page is open.
  const writer = analysisWriter(session.client, entries, recorder, context());
  let lines = $state.raw<ReadonlyMap<string, RowLine>>(new Map());
  let shown = $state.raw<Item<AnalysisSettings> | null>(writer.shown);
  /** The review open now (a row's Review Changes), with the item it kept. */
  let reviewing = $state.raw<PendingReview<AnalysisSettings> | null>(null);
  const editor = new AnalysisEditor(writer, canWrite, (next) => {
    lines = next;
    shown = writer.shown;
  }, (review) => { reviewing = review; });
  /** A row's edit starts: its baseline is what the row shows now. */
  function startEdit(row: string) {
    if (writer.item) editor.start(row, { baseline: writer.begin() });
  }
  /** The review closed: Use Yours makes the change again on the item it showed; Cancel keeps what is there. */
  function closeReview(use: boolean) {
    const review = reviewing;
    reviewing = null;
    if (!review) return;
    if (use) void editor.take(review.row);
    else editor.keep(review.row);
  }
  $effect(() => {
    if (mirrored) writer.observe(mirrored);
    shown = writer.shown;
  });

  const current = $derived(shown?.value ?? null);
  const models = $derived(current?.models ?? []);
  const running = $derived(runningModel($health));
  const choices = $derived(current ? modelChoices(current, running) : []);
  const chosen = $derived(current ? chosenModel(current, running) : { model: null, missing: null });

  // --- The detector ---------------------------------------------------------------------------------------------
  const available = analysisAvailableFor(session);
  const now = $derived(detectorNowOf($catalog ?? [], $health, $entries, $available) ?? detectorNow([], models.length, false));
  /** No model is installed. While every camera detects by itself none is missed. */
  const noModel = $derived(!!current && models.length === 0);
  const unneeded = $derived(now.state === 'unneeded');

  /**
   * The model the person picked and is asked about, with the baseline taken when the sheet opened and the model
   * it replaces then: nothing is sent until Change Model, and another admin's model change while the sheet is open is a
   * conflict, never a second restart.
   */
  type Asking = {
    readonly model: string;
    readonly baseline: Baseline<AnalysisSettings>;
    /** The model it replaces, in words and as the effective model. */
    readonly replaces: string;
    readonly replacesKey: string | null;
  };
  let asking = $state.raw<Asking | null>(null);
  /** The model last asked for: the line's Change to (or Try Again) asks again for it, never sends it on its own. */
  let lastAsked: string | null = null;
  const twoVersions = (name: string) => models.filter((each) => each.name === name).length > 1;
  /** A package's name, with its version when another version of it is installed too. */
  const modelLabel = (model: (typeof models)[number]) => modelName(model) + (twoVersions(model.name) ? ` version ${model.version}` : '');
  const askingName = $derived.by(() => {
    const model = models.find((each) => modelValue(each) === asking?.model);
    return model ? modelLabel(model) : asking?.model ?? '';
  });
  const modelSay = (value: AnalysisSettings) => {
    const model = chosenModel(value, running).model;
    return model ? modelLabel(model) : value.detector.model ?? 'none';
  };
  const canTry = $derived(!!$catalog?.length && ($recorder?.info.capabilities.includes(TRIALS_CAPABILITY) ?? false));

  /** Opens the confirmation for `model`, from what the page shows now; nothing when it is the model in use. */
  function ask(model: string) {
    const shownNow = writer.shown;
    if (!canWrite() || !shownNow || !writer.item) return;
    const inUse = effectiveModel(shownNow.value, running);
    if (model === inUse) {
      editor.clear('model');
      return;
    }
    lastAsked = model;
    asking = { model, baseline: writer.begin(), replaces: modelSay(shownNow.value), replacesKey: inUse };
  }
  function pickModel(select: HTMLSelectElement) {
    const picked = select.value;
    select.value = chosen.model ? modelValue(chosen.model) : chosen.missing ?? '';
    ask(picked);
  }
  /**
   * Change Model: sent only while the model it replaces is still the one in use. The change depends on the installed
   * packages too, so a package installed or removed meanwhile is found, from the mirror or after a 412; when that
   * changed the effective model (none set, and one that sorts first installed), the confirm opens again naming the model
   * it now replaces, and when it didn't, it is sent on the item as it is now.
   */
  async function changeModel(confirmed = asking) {
    asking = null;
    if (!confirmed) return;
    const outcome = await editor.save('model', { ...modelChange(confirmed.model), depends: ['models'] }, modelSay, confirmed.baseline);
    if (outcome?.kind !== 'conflict' || !outcome.current || outcome.moved.includes('detector.model')) return;
    const current = outcome.current;
    const baseline = { version: current.version, value: current.value };
    const inUse = effectiveModel(current.value, running);
    editor.clear('model');
    if (inUse === confirmed.replacesKey) void changeModel({ ...confirmed, baseline });
    else if (inUse !== confirmed.model) asking = { model: confirmed.model, baseline, replaces: modelSay(current.value), replacesKey: inUse };
  }
  /** The model line's button: a new confirmation, naming the model it replaces now. */
  function askAgain() {
    if (lastAsked) ask(lastAsked);
  }
  function setCompute(compute: Compute) {
    if (!current || compute === computeOf(current)) return;
    void editor.save('compute', computeChange(compute), (value) => COMPUTES.find((each) => each.value === computeOf(value))?.label ?? value.detector.compute);
  }

  /** Runs on: the choice, or what a server that finds that out itself says it runs on. */
  const place = $derived(runsOn($recorder?.info.capabilities, $health));

  /** The model row's help: what the menu (each model's name, version and licence) doesn't say. */
  const MODEL_HELP = 'Finds people, vehicles and animals. It runs on the server’s computer.';

  // --- Search in words ---------------------------------------------------------------------------------------------
  /** How it is doing, from /status, read while the page is open; null on a server that can't have it (Linux). */
  const status = statusFeedFor(session);
  const searchStatus = $derived($status.status?.search ?? null);
  const searchOn = $derived(current?.search?.enabled ?? false);
  const searchLine = $derived(searchStatus ? searchNow(searchStatus, searchOn, session.serverNowUs(), $recorder?.info.timezone ?? 'UTC') : null);
  // Events shows its field by what /info says, which is read again as search comes or goes.
  let searchState: string | null = null;
  $effect(() => {
    const next = searchStatus?.state ?? null;
    if (next !== null && searchState !== null && next !== searchState) void session.refreshInfo();
    if (next !== null) searchState = next;
  });

  // --- For every camera -----------------------------------------------------------------------------------------
  const sayDefault = (row: string) => (value: AnalysisSettings, full = false) => valueWords(ROW_KEYS[row], value.defaults, full);
  /** Saves a row's change; settles with the save (the Starts a recording picker waits for it). */
  function setDefault(row: string, patch: Record<string, unknown>) {
    return editor.save(row, defaultsChange(patch, row === 'records' ? recordDepends(patch) : []), sayDefault(row));
  }

  // --- Cameras with their own detection settings ----------------------------------------------------------------
  const owners = $derived.by(() => {
    const own = itemsIn($entries, 'camera_analysis');
    return ($catalog ?? []).flatMap((camera) => {
      const item = own.get(camera.id);
      return item && Object.keys(item.value).length ? [{ camera, item }] : [];
    });
  });
  /**
   * Use Defaults asked about: the camera's writer and baseline from when the sheet
   * opened, and the defaults the sheet shows, held while it is open: the mirror's when it first opens, and the server's,
   * read again, when it opens from a review. Each confirmation reads the defaults from the server and compares them with what the sheet
   * showed before anything is sent; moved ones ask again with the new before and after. A review keeps the item the
   * outcome reconciled until the person opens it, whatever the mirror shows meanwhile.
   */
  type Resetting = {
    readonly id: string;
    readonly name: string;
    readonly writer: ItemWriter<Own>;
    readonly baseline: Baseline<Own>;
    /**
     * The defaults the sheet shows, held while it is open: the mirror's when it first opens, then the server's as read
     * (with the read's version).
     */
    readonly shown: { readonly defaults: Defaults; readonly version: number };
  };
  let resetting = $state.raw<Resetting | null>(null);
  const held = new Map<string, Resetting>();
  let ownLines = $state.raw<ReadonlyMap<string, RowLine>>(new Map());
  const setOwnLine = (id: string, line: RowLine | null) => {
    const next = new Map(ownLines);
    if (line) next.set(id, line);
    else next.delete(id);
    ownLines = next;
  };
  const REVIEW_LINE: RowLine = { tone: 'slow', text: CHANGED_WHILE_EDITING, action: { label: 'Review Changes', kind: 'review' } };
  const UNCHECKED_LINE: RowLine = { tone: 'slow', text: FIGURES_UNCHECKED, action: { label: 'Check Again', kind: 'check-again' } };
  function openUseDefaults(id: string, name: string) {
    if (!canWrite()) return;
    const ownOf = () => itemIn(get(entries), 'camera_analysis', id);
    const item = ownOf();
    const defaults = itemIn(get(entries), 'analysis');
    if (!item || !defaults) return;
    const cameraWriter = new ItemWriter<Own>(cameraAnalysisAdapter(session.client, id, ownOf, undefined, get(session.catalog)?.find((camera) => camera.id === id)?.name), context(), item);
    held.delete(id);
    setOwnLine(id, null);
    resetting = { id, name, writer: cameraWriter, baseline: cameraWriter.begin(), shown: { defaults: defaults.value.defaults, version: defaults.version } };
  }
  /** Review Changes (or Check Again) on a camera's line: the sheet again, with the camera kept and the defaults read now. */
  async function reviewUseDefaults(id: string) {
    const target = held.get(id);
    if (!target || !canWrite()) return;
    const scope = page.current();
    const read = await session.client.analysis(scope.signal);
    if (!scope.alive || !canWrite() || held.get(id) !== target) return;
    if (!read.ok) {
      setOwnLine(id, UNCHECKED_LINE);
      return;
    }
    held.delete(id);
    setOwnLine(id, null);
    resetting = { ...target, shown: { defaults: read.value.value.defaults, version: read.value.version } };
  }
  async function useDefaults() {
    const target = resetting;
    resetting = null;
    if (!target || !canWrite()) return;
    const { id, writer: cameraWriter, baseline } = target;
    const scope = page.current();
    // The defaults it adopts, read from the server whatever the mirror's version, against what the sheet showed.
    const adopted = await readAdopted(session.client, baseline.value, target.shown.defaults, scope.signal);
    if (!scope.alive || !canWrite()) return;
    if (adopted.kind !== 'same') {
      held.set(id, adopted.kind === 'moved' ? { ...target, shown: { defaults: adopted.defaults, version: adopted.version } } : target);
      setOwnLine(id, adopted.kind === 'moved' ? REVIEW_LINE : UNCHECKED_LINE);
      return;
    }
    const mirroredOwn = itemIn(get(entries), 'camera_analysis', id);
    if (mirroredOwn) cameraWriter.observe(mirroredOwn);
    const outcome = await cameraWriter.save(baseline, useDefaultsChange(baseline.value));
    const say = (own: Own) => (Object.keys(own).length ? 'its own values' : 'the defaults');
    if (outcome.kind === 'review') {
      // The camera's own values changed while the sheet was open: reviewed on the item the outcome reconciled.
      held.set(id, { ...target, baseline: { version: outcome.current.version, value: outcome.current.value } });
      setOwnLine(id, REVIEW_LINE);
    } else {
      // Any other line's action (Try Again) asks again with the sheet.
      if (outcome.kind !== 'saved') held.set(id, target);
      setOwnLine(id, analysisLine(outcome, say, cameraWriter.shown?.value ?? {}));
    }
  }
</script>

{#snippet compute()}
  <Segmented name="detector-compute" labelledby="detector-compute-title" options={COMPUTES} value={current ? computeOf(current) : 'ane'}
    onchange={setCompute} data-analysis-control="compute" />
{/snippet}
{#snippet runsOnName()}
  <span class="place" data-detector-place>{place.name}</span>
{/snippet}
{#snippet modelControl()}
  {#if models.length}
    <select class="nf-select" aria-label="Model" value={chosen.model ? modelValue(chosen.model) : chosen.missing ?? ''}
      onchange={(event) => pickModel(event.currentTarget)} data-analysis-control="model">
      {#each choices as model (modelValue(model))}<option value={modelValue(model)}>{modelLine(model)}</option>{/each}
      {#if chosen.missing}<option value={chosen.missing}>{chosen.missing} (not installed)</option>{/if}
    </select>
  {/if}
{/snippet}
{#snippet searchControl()}
  <label class="nf-switch-hit">
    <input type="checkbox" role="switch" class="nf-switch" aria-label="Search events in words" checked={searchOn}
      onchange={(event) => { const on = event.currentTarget.checked; void editor.save('search', searchChange(on), (value) => (value.search?.enabled ? 'On' : 'Off')); }} data-analysis-control="search" />
  </label>
{/snippet}
{#snippet searchDetail()}
  {#if searchLine}<span class="now search-now {searchLine.tone}" data-search-state={searchStatus?.state}>{searchLine.words}</span>{/if}
{/snippet}
{#snippet nowControl()}
  <span class="now {now.state}" class:warning={now.warning && now.state !== 'unavailable'} data-detector-now={now.state}>{now.label}</span>
{/snippet}

<SectionPage {section} description="How the server finds people, vehicles and animals. Every camera follows these unless it has its own.">
  {#if !current}
    <p class="quiet" data-detection-missing>{$entries ? 'This server has no detection settings.' : 'Loading…'}</p>
  {:else}
    <div data-detection-page data-no-model={noModel ? '' : undefined}>
      <SettingsGroup title="Detector" name="detector">
        {#snippet footnote()}Another model is added on the server’s computer with <code>spywake models install</code>. Changing the model restarts detection on every camera: events going on end, and past events keep what was found.{/snippet}
        {#if noModel}
          <SettingsRow id="model" title="Model" help={unneeded ? 'None is installed, and none is needed: every camera detects by itself.' : 'No detector is installed. On the server’s computer, run “spywake models install”.'} />
        {:else}
          <SettingsRow id="model" title="Model" help={chosen.model ? MODEL_HELP : `${chosen.missing} isn’t installed now. Choose one that is.`}
            control={modelControl} line={lines.get('model')} onlineaction={askAgain} />
        {/if}
        <SettingsRow id="runs-on" title="Runs on" help={place.help} control={place.choice ? compute : place.name ? runsOnName : undefined} dim={noModel}
          line={place.choice ? lines.get('compute') : place.line} onlineaction={() => editor.action('compute')} />
        <SettingsRow id="now" title="Now" help={now.words} control={nowControl} />
      </SettingsGroup>
      <span id="detector-compute-title" hidden>Runs on</span>

      <LookAgain {canWrite} />

      {#if current.search && searchStatus}
        <SettingsGroup title="Search" name="search">
          <SettingsRow id="search" title="Search events in words" help="Results are pictures that resemble your words. Everything stays on this server."
            control={searchControl} detail={searchDetail} line={lines.get('search')} onlineaction={() => editor.action('search')} />
        </SettingsGroup>
      {/if}

      <SettingsGroup title="For every camera" name="defaults">
        <AnalysisRows values={current.defaults} each dim={noModel && !unneeded} {lines} onset={setDefault} onusedefault={() => {}}
          onlineaction={(row) => editor.action(row)} onstart={startEdit} onend={(row) => editor.end(row)} advanced="/settings/detection/advanced" />
      </SettingsGroup>

      <SettingsGroup title="Cameras with their own detection settings" name="own-detection"
        footnote="Use Defaults removes only a camera’s own detection values; its recording and camera video stay.">
        {#each owners as { camera, item } (camera.id)}
          <div class="own" data-current-row="own-detection" data-own-camera={camera.id}>
            <a class="thumb" href="/settings/cameras/{camera.id}" tabindex="-1" aria-hidden="true"><CameraStill cameraId={camera.id} disabled={camera.state === 'disabled'} every={10_000} /></a>
            <span class="label">
              <a class="name sw-link" href="/settings/cameras/{camera.id}">{camera.name}</a>
              <span class="help" data-own-words>{ownWords(item.value, current.defaults).join(' · ')}</span>
              {#if ownLines.get(camera.id)}<RowLineView line={ownLines.get(camera.id)!} onaction={() => reviewUseDefaults(camera.id)} />{/if}
            </span>
            <button type="button" class="nf-btn" disabled={$connection.down}
              onclick={() => openUseDefaults(camera.id, camera.name)} data-use-defaults={camera.id}>Use Defaults</button>
          </div>
        {:else}
          <p class="none" data-own-none>Every camera follows these defaults.</p>
        {/each}
      </SettingsGroup>
    </div>
  {/if}
</SectionPage>

{#if asking}
  <ConfirmSheet title="Change the detector to {askingName}?" confirm="Change Model" name="model" wide={canTry} onconfirm={() => changeModel()} oncancel={() => { asking = null; }}>
    <p data-model-replaces>It replaces {asking.replaces}.</p>
    <p>Detection restarts on every camera. Events going on end, and past events keep what was found.</p>
    {#if canTry}
      {#key asking.model}<TryModel model={asking.model} name={askingName} cameras={($catalog ?? []).map(({ id, name }) => ({ id, name }))} />{/key}
    {/if}
  </ConfirmSheet>
{/if}

{#if reviewing}
  {@const review = reviewing}
  {@const [nowWords, yoursWords] = reviewWords(review)}
  <RowReview row={review.row} title={rowTitle(review.row)} now={nowWords} yours={yoursWords}
    onuse={() => closeReview(true)} onkeep={() => closeReview(false)} />
{/if}

{#if resetting && current}
  {@const own = resetting.baseline.value}
  {@const unknown = unknownOverrides(own)}
  <ConfirmSheet title="Use the defaults for {resetting.name}’s detection?" confirm="Use Defaults" name="use-defaults" onconfirm={useDefaults} oncancel={() => { resetting = null; }}>
    <p>These of its own values go, and it follows the defaults for them:</p>
    <ul class="changes" data-use-defaults-list>
      {#each resetWords(own, resetting.shown.defaults) as words (words)}<li>{words}</li>{/each}
    </ul>
    {#if unknown.length}
      <p data-use-defaults-unknown>{unknown.length} {unknown.length === 1 ? 'setting' : 'settings'} this version of the app doesn’t know:
        {#each unknown as key, index (key)}{index ? ', ' : ''}<code>{key}</code>{/each}</p>
    {/if}
    <p>Its recording and camera video stay as they are.</p>
  </ConfirmSheet>
{/if}

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  code {
    padding: 1px 5px;
    border-radius: 4px;
    background: var(--sw-raised);
    font-family: var(--sw-mono);
    font-size: 0.92em;
    color: var(--sw-text);
  }

  /* What the detector runs on, where there is nothing to choose: a processor's name is long, and wraps. */
  .place {
    max-width: 260px;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    text-align: right;
    color: var(--sw-text-2);
  }

  .now {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--sw-size-caption);
    white-space: nowrap;
    color: var(--sw-text-2);
  }

  .now::before {
    content: "";
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--sw-text-3);
  }

  .search-now {
    display: flex;
    align-items: baseline;
    margin-top: var(--sw-2);
    white-space: normal;
  }

  .now.running::before {
    background: var(--sw-live);
  }

  .now.behind::before,
  .now.slowed::before {
    background: var(--sw-slow);
  }

  .now.unavailable::before {
    background: var(--sw-bad);
  }

  /* Starting and Waiting: no dot, nothing wrong yet. */
  .now.starting::before,
  .now.waiting::before {
    display: none;
  }

  /* A newer version of the model didn't load: amber whatever the state but Unavailable. */
  .now.warning::before {
    display: block;
    background: var(--sw-slow);
  }

  .own {
    display: flex;
    align-items: center;
    gap: var(--sw-5);
    min-height: 56px;
    padding: 10px var(--sw-6);
  }

  .own + .own {
    border-top: 1px solid var(--sw-hairline);
  }

  .thumb {
    flex: none;
    width: 64px;
    border-radius: 6px;
    overflow: hidden;
  }

  .label {
    flex: 1;
    min-width: 0;
  }

  .name {
    display: block;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    color: var(--sw-text);
    text-decoration: none;
  }

  .help {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .none {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .changes {
    margin: 0 0 10px;
    padding-left: 18px;
  }

  @media (max-width: 699px) {
    .own {
      flex-wrap: wrap;
      padding: 11px 14px;
    }

    .own .nf-btn {
      margin-left: auto;
    }
  }

  @media (pointer: coarse) {
    .own .nf-btn {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
