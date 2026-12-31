<!--
  Settings → Storage, at /settings/storage.

  - **Footage:** each location with its name, folder, the cameras that record there, a bar and the server's days
    ("About 72 days"), and Keep free, which saves at once. Locations on one drive (the same volume ID in `/status`)
    share the drive's used and free figures: the bar shows that drive once, with each location's footage in it. A
    location that isn't connected is marked so, says which cameras record there and that nothing is deleted from it
    while it's away, and the page shows the amber banner. When `/status` gives its fault, the mark, the line
    and the banner say what is wrong and since when; the images and index rows say it too. Add Location… and Edit… open `LocationSheet`; Remove is in it.
  - **Stills and event pictures:** the images location (or the data folder) with its size; Edit… for its name and Keep
    free; Keep stills up to (capability analysis.preview) through the shared analysis adapter; Move to another folder
    as the command.
  - **Index:** its own location where one is configured, otherwise the data folder, with its size.
  - **Set on the server's computer:** the footage cap and the segment length with Copy Command, and their values only with
    `server.settings`.

  The locations come from the admin mirror; the figures from the session's `/status` feed, shared with the sidebar's
  dot; `/server-settings` is read when the page opens and when the server answers again. Every write goes through the settings writer
  in this page's own scope, so leaving the page ends its sheets and pending work.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import { get } from 'svelte/store';
  import type { AnalysisSettings, Space, Storage } from '../../lib/sw/api';
  import { itemIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import { namesText } from '../words';
  import { formatClock } from '../tile-state';
  import AmountSheet from './AmountSheet.svelte';
  import { AnalysisEditor } from './analysis-editor';
  import { CAP, stillsSpaceChange, TIMED_CAP, timedStillsSpaceChange } from './analysis-writes';
  import { useSettings } from './context';
  import { analysisWriter } from './detection-item';
  import DriveBar from './DriveBar.svelte';
  import { ItemWriter, type Baseline, type Change, type Item } from './engine';
  import { outcomeLine, SAVING, unclearText, UNCONFIRMED, type RowLine as Line } from './lines';
  import LocationSheet, { type Carried, type Later } from './LocationSheet.svelte';
  import { codeParts, useCopy, useServerSettings } from './on-mac';
  import { mirrorValues, recordingMirror } from './recording-data';
  import RowLine from './RowLine.svelte';
  import { usePage, type Scope } from './scope';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import {
    awayBanner, bytesText, camerasAt, daysText, faultLine, faultTag, footageDrives, footageOnDrive, IMAGES_MOVE_COMMAND, imagesPlace, indexPlace, stoppedAt,
    onMacRows, recordHereText, reserveBytes, reserveField, stillsCapChoices, TIMED_STILLS_DEFAULT_BYTES, TIMED_STILLS_MIN_GB, timedStillsTotals, timedStillsTotalsText,
  } from './storage';
  import { camerasFor, reserveChange, statusFeedFor, storageAdapter, storageLocations } from './storage-data';
  import './notifications.css';

  let { section }: { section: Section } = $props();

  const session = useSession();
  const settings = useSettings();
  const { entries, recorder, catalog, connection } = session;
  const feed = statusFeedFor(session);

  // This page's scope: its writers and sheets end with it.
  const page = usePage();
  const context = () => page.current().context(settings.engine);
  const canWrite = () => settings.canWrite() && page.current().alive;

  const timedStillsCapable = $derived($recorder?.info.capabilities.includes('stills.timed') ?? false);
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  /** When a location's fault began, as a time of day in the server's zone. */
  const clock = (ms: number) => formatClock(ms, session.serverNowUs() / 1000, timeZone);

  const locations = $derived(storageLocations($entries));
  const status = $derived($feed.status);
  const policies = $derived(mirrorValues(recordingMirror($entries)));
  const presets = $derived(policies.presets);
  const defaults = $derived(policies.defaults ?? undefined);
  const cameras = $derived(camerasFor(policies.cameras, $catalog));
  const images = $derived(imagesPlace(locations, status));
  const drives = $derived(footageDrives(locations, status, images.kind === 'location' ? images.location : null));
  const index = $derived(indexPlace(locations, status));
  const recordingAt = (id: string) => camerasAt(id, cameras, presets, defaults, true);
  const usingAt = (id: string) => camerasAt(id, cameras, presets, defaults, false);
  const away = $derived(drives.flatMap((drive) => drive.locations.filter((each) => each.away)));
  /** A footage location the page has and that isn't away: a stream saving there keeps recording. */
  const connectedAt = (id: string) => locations.some((each) => each.id === id) && !away.some((each) => each.id === id);

  // --- Set on the server's computer ----------------------------------------------------------------------------------------
  const serverSettings = useServerSettings(page);
  const { copied, copy } = useCopy();
  const onMac = $derived(onMacRows($serverSettings, locations));

  // --- Keep free, per location: saved at once --------------------------------------------------------------------
  /** Each location's writer, in the scope it was made in: made again when the page's scope is (a sign-in again). */
  const writers = new Map<string, { readonly scope: Scope; readonly writer: ItemWriter<Storage> }>();
  function writerFor(id: string): ItemWriter<Storage> {
    const scope = page.current();
    const known = writers.get(id);
    if (known && known.scope === scope) return known.writer;
    const mirrored = () => itemIn(get(entries), 'storage', id);
    const writer = new ItemWriter<Storage>(storageAdapter(session.client, id, mirrored), scope.context(settings.engine), mirrored());
    writers.set(id, { scope, writer });
    return writer;
  }
  let reserveLines = $state.raw<ReadonlyMap<string, Line>>(new Map());
  /** What each Keep free field shows: the writer's shown item (the person's value while it is out). */
  let shownReserve = $state.raw<ReadonlyMap<string, number>>(new Map());
  const drafts = new Map<string, Baseline<Storage>>();
  /** The text each Keep free field showed when its edit began: left as it was, nothing is sent. */
  const startedText = new Map<string, string>();
  /** What the person has typed into a Keep free field being edited: the mirror never replaces it. */
  let typing = $state.raw<ReadonlyMap<string, string>>(new Map());
  function setTyping(id: string, text: string | null) {
    const next = new Map(typing);
    if (text === null) next.delete(id);
    else next.set(id, text);
    typing = next;
  }
  const lastReserve = new Map<string, Change<Storage>>();
  function setLine(id: string, line: Line | null) {
    const next = new Map(reserveLines);
    if (line) next.set(id, line);
    else next.delete(id);
    reserveLines = next;
  }
  function refreshShown() {
    shownReserve = new Map(locations.flatMap(({ id }) => {
      const shown = writers.get(id)?.writer.shown?.value.reserve_bytes;
      return shown === undefined ? [] : [[id, shown] as const];
    }));
  }
  $effect(() => {
    for (const { id, item } of locations) writerFor(id).observe(item);
    untrack(refreshShown);
  });
  const sayReserve = (value: Storage) => (value.reserve_bytes ? bytesText(value.reserve_bytes) : 'nothing');

  function startReserve(id: string, input: HTMLInputElement) {
    const writer = writerFor(id);
    if (!writer.item) return;
    drafts.set(id, writer.begin());
    startedText.set(id, input.value);
  }
  function endReserve(id: string, input: HTMLInputElement) {
    drafts.delete(id);
    startedText.delete(id);
    setTyping(id, null);
    const shown = writerFor(id).shown?.value.reserve_bytes;
    if (shown !== undefined) input.value = reserveField(shown);
  }
  async function saveReserve(id: string, change: Change<Storage>, baseline?: Baseline<Storage>) {
    const writer = writerFor(id);
    if (!canWrite() || !writer.item) return;
    lastReserve.set(id, change);
    setLine(id, null);
    const from = baseline ?? writer.begin();
    const pending = writer.save(from, change, (step) => {
      if (step.kind === 'saving') setLine(id, { tone: 'info', text: SAVING });
      else if (step.kind === 'unclear') setLine(id, { tone: 'bad', text: UNCONFIRMED });
      else setLine(id, { tone: 'bad', text: unclearText(step.observed, (item) => sayReserve(item.value)) });
    }, 'Keep free');
    refreshShown();
    const outcome = await pending;
    refreshShown();
    const shown = writer.shown?.value;
    setLine(id, shown ? outcomeLine(outcome, { say: sayReserve, shown }) : null);
  }
  function commitReserve(id: string, input: HTMLInputElement) {
    const baseline = drafts.get(id);
    const started = startedText.get(id);
    const typed = typing.get(id);
    drafts.delete(id);
    startedText.delete(id);
    setTyping(id, null);
    // Only typing makes an edit: a value the mirror put into the untouched field isn't the person's,
    // and text typed back to what the field began with stands for the stored bytes. Nothing to send either way.
    if (typed === undefined || typed === started) {
      if (reserveLines.get(id)?.text.startsWith('Use a number')) setLine(id, null);
      return;
    }
    const bytes = reserveBytes(typed);
    if (bytes === null) {
      setLine(id, { tone: 'bad', text: 'Use a number of GB, such as 100.' });
      return;
    }
    const shown = writerFor(id).shown?.value.reserve_bytes;
    if (bytes === shown) {
      if (reserveLines.get(id)?.text.startsWith('Use a number')) setLine(id, null);
      input.value = reserveField(bytes);
      return;
    }
    void saveReserve(id, reserveChange(bytes), baseline);
  }
  function reserveKey(id: string, event: KeyboardEvent & { currentTarget: HTMLInputElement }) {
    if (event.key === 'Enter') {
      event.preventDefault();
      event.currentTarget.blur();
    } else if (event.key === 'Escape') {
      // Escape ends the edit before the field loses the focus, so its blur saves nothing.
      event.preventDefault();
      event.stopPropagation();
      const input = event.currentTarget;
      endReserve(id, input);
      input.dataset.ended = '';
      input.blur();
    }
  }
  function blurReserve(id: string, input: HTMLInputElement) {
    if (input.dataset.ended !== undefined) {
      delete input.dataset.ended;
      return;
    }
    commitReserve(id, input);
  }
  /** The line's button: Change to and Try Again make the last change again, from what the server has now. */
  function reserveAgain(id: string) {
    const change = lastReserve.get(id);
    if (change) void saveReserve(id, { ...change, retry: true });
  }

  // --- Keep stills up to, through the shared analysis adapter --------------------------------------------------
  const analysis = analysisWriter(session.client, entries, recorder, context());
  let stillsLines = $state.raw<ReadonlyMap<string, Line>>(new Map());
  let shownAnalysis = $state.raw<Item<AnalysisSettings> | null>(analysis.shown);
  const editor = new AnalysisEditor(analysis, canWrite, (next) => {
    stillsLines = next;
    shownAnalysis = analysis.shown;
  });
  const mirroredAnalysis = $derived(itemIn($entries, 'analysis'));
  $effect(() => {
    if (mirroredAnalysis) analysis.observe(mirroredAnalysis);
    shownAnalysis = analysis.shown;
  });
  const stillsCap = $derived(shownAnalysis?.value[CAP] ?? null);
  const timedStillsCap = $derived(shownAnalysis ? (shownAnalysis.value[TIMED_CAP] ?? TIMED_STILLS_DEFAULT_BYTES) : null);
  const timedTotals = $derived(timedStillsCapable ? timedStillsTotals(status?.timed_stills) : null);
  const sayCap = (value: AnalysisSettings) => (value[CAP] == null ? 'the server’s default' : bytesText(value[CAP]));
  const sayTimedCap = (value: AnalysisSettings) => bytesText(value[TIMED_CAP] ?? TIMED_STILLS_DEFAULT_BYTES);
  /** Keys that open a select's pop-up, as the detection rows take them (AnalysisRows.svelte). */
  const OPENING_KEYS = new Set([' ', 'Enter', 'ArrowDown', 'ArrowUp']);
  /** Each opening of the menu (focus, a pointer, an opening key) starts the edit from what it shows then. */
  function startCap() {
    if (analysis.item) editor.start('stills-cap', { baseline: analysis.begin() });
  }
  /** Escape closes the menu without a choice: the edit ends. */
  function capKey(event: KeyboardEvent) {
    if (event.key === 'Escape') editor.end('stills-cap');
    else if (OPENING_KEYS.has(event.key)) startCap();
  }
  function setStillsCap(bytes: number) {
    if (bytes === stillsCap) {
      editor.end('stills-cap');
      return;
    }
    void editor.save('stills-cap', stillsSpaceChange(bytes), sayCap);
  }

  // --- The sheets ----------------------------------------------------------------------------------------------------
  // Outcomes that arrived after their sheet closed: on the location's row, or the footage group.
  let locationLines = $state.raw<ReadonlyMap<string, Line>>(new Map());
  let footageLine = $state.raw<Line | null>(null);
  /** An Add whose outcome was unclear when its sheet closed, by its location's ID: the mirror bringing it settles it. */
  let adding = $state.raw<string | null>(null);
  $effect(() => {
    const made = adding === null ? undefined : locations.find((each) => each.id === adding);
    if (!made) return;
    adding = null;
    footageLine = { tone: 'info', text: `“${made.item.value.name}” was added.` };
  });
  function laterLine(later: Later) {
    if (!page.current().alive || !later.line) return;
    if (later.adds) adding = later.adds;
    if (later.id === null || !locations.some((each) => each.id === later.id)) {
      footageLine = later.line;
      return;
    }
    locationLines = new Map(locationLines).set(later.id, later.line);
  }
  function clearLines(id: string | null) {
    footageLine = null;
    if (id === null || !locationLines.has(id)) return;
    const next = new Map(locationLines);
    next.delete(id);
    locationLines = next;
  }

  type Sheet =
    | { readonly kind: 'add'; readonly scope: Scope }
    | { readonly kind: 'edit'; readonly id: string; readonly scope: Scope; readonly writer: ItemWriter<Storage>; readonly note?: Line; readonly carried?: Carried | null }
    | { readonly kind: 'timed-cap'; readonly scope: Scope; readonly start: number };
  let sheet = $state.raw<Sheet | null>(null);
  function closeSheet() {
    const open = sheet;
    sheet = null;
    if (open?.kind === 'timed-cap') editor.end('timed-stills-cap');
    open?.scope.end();
  }
  function openTimedCap() {
    if (!canWrite() || !analysis.item || timedStillsCap === null) return;
    closeSheet();
    editor.start('timed-stills-cap', { baseline: analysis.begin() });
    sheet = { kind: 'timed-cap', scope: page.current().child(), start: Math.round(timedStillsCap / 1e9) };
  }
  function setTimedStillsCap(gb: number) {
    const open = sheet;
    sheet = null;
    open?.scope.end();
    const bytes = gb * 1_000_000_000;
    if (bytes === timedStillsCap) {
      editor.end('timed-stills-cap');
      return;
    }
    void editor.save('timed-stills-cap', timedStillsSpaceChange(bytes), sayTimedCap);
  }
  function openAdd() {
    if (!canWrite()) return;
    closeSheet();
    clearLines(null);
    sheet = { kind: 'add', scope: page.current().child() };
  }
  /**
   * `note`: a line the sheet opens with, and `carried`: values typed since, when an Add became this edit.
   */
  function openEdit(id: string, note?: Line, carried?: Carried | null) {
    if (!canWrite()) return;
    closeSheet();
    // The row's writer: a Keep free save still out goes first, and the sheet opens on what it leaves.
    const writer = writerFor(id);
    if (!writer.item) return;
    clearLines(id);
    sheet = { kind: 'edit', id, scope: page.current().child(), writer, note, carried };
  }
  const sheetItem = $derived(sheet?.kind === 'edit' ? itemIn($entries, 'storage', sheet.id) : null);
  // A location removed (here or elsewhere) while its sheet is closed leaves no writer behind.
  $effect(() => {
    const ids = new Set(locations.map((each) => each.id));
    for (const id of writers.keys()) if (!ids.has(id)) writers.delete(id);
  });

  /** Locations' names in quotes, as a list: "“Archive” and “Recordings”". */
  const quoted = (list: readonly { readonly item: { readonly value: Storage } }[]) => namesText(list.map((each) => `“${each.item.value.name}”`));
</script>

{#snippet help(text: string)}
  {#each codeParts(text) as { code, part }, i (i)}{#if code}<code>{part}</code>{:else}{part}{/if}{/each}
{/snippet}
{#snippet copyButton(command: string)}
  <button type="button" class="nf-btn" onclick={() => copy(command)} data-copy-command={command}>{$copied === command ? 'Copied' : 'Copy Command'}</button>
{/snippet}
{#snippet notConnected(space: Space | null)}
  <span class="tag" data-not-connected data-fault={space?.fault?.code}>{faultTag(space)}</span>
{/snippet}
{#snippet faultRow(space: Space | null)}
  {@const why = faultLine(space, false, clock)}
  {#if why}<RowLine line={{ tone: 'slow', text: why }} />{/if}
{/snippet}
{#snippet addAction()}
  <button type="button" class="nf-link" disabled={$connection.down} onclick={openAdd} data-location-add>Add Location…</button>
{/snippet}

<SectionPage {section} description="Where footage, stills and the index are kept, and how long they last.">
  {#if !$entries}
    <p class="quiet" data-storage-missing>Loading…</p>
  {:else}
    <div data-storage-page>
      {#each away as location (location.id)}
        {@const stopped = stoppedAt(location.id, cameras, presets, defaults, connectedAt)}
        {@const words = awayBanner(location.item.value.name, stopped.cameras, stopped.streams, location.space?.fault)}
        <div class="banner" role="status" data-storage-away={location.id}>
          <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M10 3.5 17.5 16.5h-15z" /><path d="M10 8.5v3.5M10 14.3v.2" /></svg>
          <p><b>{words.lead}</b> {words.text}</p>
        </div>
      {/each}

      <!-- Keep free's search anchor is the footage group, there whatever state the first location is in. -->
      <div class="anchor" data-settings-row="keep-free">
      <SettingsGroup title="Footage" name="footage" action={addAction} footnote="Days are the server’s estimate at the rate it is writing now.">
        {#if footageLine}<div class="row" data-footage-line><RowLine line={footageLine} /></div>{/if}
        {#each drives as drive, d (drive.key)}
          {@const shared = drive.locations.length > 1}
          {#if shared}
            <div class="row drive" data-drive={drive.key} data-drive-locations={drive.locations.length} data-settings-row={d === 0 ? 'footage' : undefined}>
              <span class="label">
                <span class="title">One drive</span>
                <span class="help">{namesText(drive.locations.map((each) => `“${each.item.value.name}”`))} are on the same drive, so its space is shown once.</span>
                {#if drive.bar}<DriveBar bar={drive.bar} named />{/if}
              </span>
            </div>
          {/if}
          {#each drive.locations as location, l (location.id)}
            {@const value = location.item.value}
            {@const here = recordHereText(recordingAt(location.id))}
            {@const days = location.away ? null : daysText(location.space?.estimated_days)}
            <div class="row" class:sub={shared} data-location={location.id} data-drive-key={drive.key}
              data-settings-row={!shared && d === 0 && l === 0 ? 'footage' : undefined}>
              <span class="label">
                <span class="title">{value.name}{#if location.away}{@render notConnected(location.space)}{/if}</span>
                <span class="help"><span class="mono">{value.directory}</span>{here ? ` · ${here}` : ''}</span>
                {#if location.away}<RowLine line={{ tone: 'slow', text: faultLine(location.space, true, clock)! }} />{/if}
                {#if locationLines.get(location.id)}<RowLine line={locationLines.get(location.id)!} />{/if}
                {#if !shared && drive.bar}<DriveBar bar={drive.bar} />{/if}
              </span>
              <span class="control">
                <span class="val" data-days>{days ?? '—'}</span>
                <button type="button" class="nf-btn nf-small" disabled={$connection.down} onclick={() => openEdit(location.id)} data-location-edit={location.id}>Edit…</button>
              </span>
            </div>
            {#if !location.away}
              {@const line = reserveLines.get(location.id)}
              <div class="row" class:sub={shared} data-keep-free={location.id} data-stored={value.reserve_bytes}>
                <span class="label">
                  <span class="title">Keep free{shared ? ` on “${value.name}”` : ''}</span>
                  <span class="help">Before the drive gets this full, the oldest footage is deleted to make room.</span>
                  {#if line}<RowLine {line} onaction={() => reserveAgain(location.id)} />{/if}
                </span>
                <span class="control">
                  <span class="amount">
                    <input class="nf-field" type="text" inputmode="decimal" aria-label="Keep free on {value.name}, in GB"
                      value={typing.get(location.id) ?? reserveField(shownReserve.get(location.id) ?? value.reserve_bytes)}
                      oninput={(event) => setTyping(location.id, event.currentTarget.value)}
                      data-settings-autosave onfocus={(event) => startReserve(location.id, event.currentTarget)} onblur={(event) => blurReserve(location.id, event.currentTarget)}
                      onkeydown={(event) => reserveKey(location.id, event)} data-keep-free-field={location.id} />
                    GB
                  </span>
                </span>
              </div>
            {/if}
          {/each}
        {:else}
          <p class="none" data-settings-row="footage" data-footage-none>No footage location yet. Add Location… chooses a folder on the server’s computer for footage.</p>
        {/each}
      </SettingsGroup>
      </div>

      <SettingsGroup title="Stills and event pictures" name="images">
        {#if images.kind === 'location'}
          {@const value = images.location.item.value}
          {@const space = images.space}
          {@const drive = footageOnDrive(space, locations, status)}
          <div class="row" data-settings-row="images" data-images-row="location">
            <span class="label">
              <span class="title">{value.name}{#if space && !space.mounted}{@render notConnected(space)}{/if}</span>
              <span class="help"><span class="mono">{value.directory}</span>{drive.length ? ` · on the same drive as ${quoted(drive)}` : ''}. Its name and Keep free can be changed here; its folder only on the server’s computer.</span>
              {#if space && !space.mounted}{@render faultRow(space)}{/if}
              {#if locationLines.get(images.location.id)}<RowLine line={locationLines.get(images.location.id)!} />{/if}
            </span>
            <span class="control">
              {#if space?.images_bytes != null}<span class="val" data-images-size>{bytesText(space.images_bytes)}</span>{/if}
              <button type="button" class="nf-btn nf-small" disabled={$connection.down} onclick={() => openEdit(images.location.id)} data-location-edit={images.location.id}>Edit…</button>
            </span>
          </div>
        {:else}
          {@const figures = images.figures}
          {@const drive = footageOnDrive(figures, locations, status)}
          <div class="row" data-settings-row="images" data-images-row="data">
            <span class="label">
              <span class="title">In the data folder</span>
              <span class="help">No separate images location. Stills and event pictures are kept in the data folder, with the server’s settings{drive.length ? `, on the same drive as ${quoted(drive)}, and counted here, not under ${drive.length === 1 ? 'it' : 'them'}` : ''}.</span>
            </span>
            {#if figures?.images_bytes != null}<span class="control"><span class="val" data-images-size>{bytesText(figures.images_bytes)}</span></span>{/if}
          </div>
        {/if}
        {#if stillsCap !== null}
          {@const line = stillsLines.get('stills-cap')}
          <div class="row" data-settings-row="stills-cap">
            <span class="label">
              <span class="title">Keep stills up to</span>
              <span class="help">Past this, the oldest stills go first. Applies to stored stills. Event pictures are kept as long as their events.</span>
              {#if line}<RowLine {line} onaction={() => editor.action('stills-cap')} />{/if}
            </span>
            <span class="control">
              <select class="nf-select" aria-label="Keep stills up to" value={String(stillsCap)}
                onfocus={startCap} onpointerdown={startCap} onkeydown={capKey} onblur={() => editor.end('stills-cap')}
                onchange={(event) => setStillsCap(Number(event.currentTarget.value))} data-stills-cap>
                {#each stillsCapChoices(stillsCap) as bytes (bytes)}<option value={String(bytes)}>{bytesText(bytes)}</option>{/each}
              </select>
            </span>
          </div>
        {/if}
        {#if timedStillsCapable && timedStillsCap !== null}
          {@const line = stillsLines.get('timed-stills-cap')}
          <div class="row" data-settings-row="timed-stills-cap">
            <span class="label">
              <span class="title">Full-size stills</span>
              <span class="help">Past this, the oldest full-size stills go first.{#if timedTotals}{' '}<span data-timed-stills-totals>{timedStillsTotalsText(timedTotals)}</span> stored.{/if}</span>
              {#if line}<RowLine {line} onaction={() => editor.action('timed-stills-cap')} />{/if}
            </span>
            <span class="control">
              <span class="val" data-timed-stills-cap>{bytesText(timedStillsCap)}</span>
              <button type="button" class="nf-btn nf-small" disabled={$connection.down} onclick={openTimedCap} data-timed-stills-cap-edit>Change…</button>
            </span>
          </div>
        {/if}
        <div class="row" data-settings-row="move-images">
          <span class="label">
            <span class="title">Move to another folder</span>
            <span class="help">The server has to be stopped for a move. On the server’s computer, run <code>{IMAGES_MOVE_COMMAND}</code></span>
          </span>
          <span class="control">{@render copyButton(IMAGES_MOVE_COMMAND)}</span>
        </div>
      </SettingsGroup>

      <SettingsGroup title="Index" name="index">
        {#if index.kind === 'location'}
          {@const value = index.location.item.value}
          {@const space = index.space}
          {@const drive = footageOnDrive(space, locations, status)}
          <div class="row" data-settings-row="index" data-index-row="location">
            <span class="label">
              <span class="title">{value.name}{#if space && !space.mounted}{@render notConnected(space)}{/if}</span>
              <span class="help"><span class="mono">{value.directory}</span>{drive.length ? ` · on the same drive as ${quoted(drive)}` : ''}. The index of every location’s footage.</span>
              {#if space && !space.mounted}{@render faultRow(space)}{/if}
            </span>
            {#if status}<span class="control"><span class="val" data-index-size>{bytesText(status.index_bytes)}</span></span>{/if}
          </div>
        {:else}
          <div class="row" data-settings-row="index" data-index-row="data">
            <span class="label">
              <span class="title">In the data folder</span>
              <span class="help">No separate index location. The index of every location’s footage is kept in the data folder, with the server’s settings.</span>
            </span>
            {#if status}<span class="control"><span class="val" data-index-size>{bytesText(status.index_bytes)}</span></span>{/if}
          </div>
        {/if}
      </SettingsGroup>

      <SettingsGroup title="Set on the server’s computer" name="on-mac"
        footnote="Shown here so nobody has to look them up. They’re changed on the server’s computer with the spywake command.">
        {#each onMac as row (row.id)}
          <div class="row" data-settings-row={row.id} data-on-mac={row.id}>
            <span class="label">
              <span class="title">{row.title}</span>
              <span class="help">{@render help(row.help)}</span>
            </span>
            <span class="control">
              {#if row.value !== null}<span class="val" data-on-mac-value>{row.value}</span>{/if}
              {@render copyButton(row.command)}
            </span>
          </div>
        {/each}
      </SettingsGroup>
    </div>
  {/if}
</SectionPage>

{#if sheet?.kind === 'add'}
  <LocationSheet {locations} scope={sheet.scope} writes={page.current()} onlater={laterLine} onadded={(id, note, carried) => openEdit(id, note, carried)} onclose={closeSheet} />
{:else if sheet?.kind === 'edit'}
  {@const open = sheet}
  {@const item = sheetItem}
  {#key open.id}
    <LocationSheet id={open.id} writer={open.writer} mirrored={item} purpose={item?.value.purpose ?? 'footage'} using={usingAt(open.id)} {locations} note={open.note} carried={open.carried} scope={open.scope}
      writes={page.current()} onlater={laterLine} onclose={closeSheet} />
  {/key}
{:else if sheet?.kind === 'timed-cap'}
  <AmountSheet title="Full-size stills" unit="GB" min={TIMED_STILLS_MIN_GB}
    help="Keep full-size stills up to this much space across all cameras (at least 10 GB)."
    start={sheet.start} onset={setTimedStillsCap} onclose={closeSheet} />
{/if}

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .banner {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    margin: 14px 0 0;
    padding: 10px 14px;
    border-radius: 10px;
    background: rgba(217, 164, 65, 0.08);
    box-shadow: inset 0 0 0 1px rgba(217, 164, 65, 0.45);
    font-size: var(--sw-size-small);
    line-height: 1.45;
  }

  .banner p {
    margin: 0;
  }

  .banner b {
    font-weight: var(--sw-weight-semibold);
  }

  .banner .ic {
    margin-top: 1px;
    width: 18px;
    height: 18px;
    flex: none;
    fill: none;
    stroke: var(--sw-slow);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .row {
    display: flex;
    align-items: center;
    gap: var(--sw-6);
    min-height: 48px;
    padding: 10px var(--sw-6);
    scroll-margin: var(--sw-9);
  }

  .row + .row {
    border-top: 1px solid var(--sw-hairline);
  }

  .row.sub {
    padding-left: calc(var(--sw-6) + 14px);
  }

  .row:global([data-found]),
  .anchor:global([data-found]) :global([data-settings-group="footage"] .rows) {
    animation: found 2.4s var(--sw-ease-out);
  }

  .anchor {
    scroll-margin: var(--sw-9);
  }

  @keyframes found {
    0%,
    40% {
      background: var(--sw-accent-tint);
    }

    100% {
      background: transparent;
    }
  }

  .label {
    flex: 1;
    min-width: 0;
  }

  .title,
  .help {
    display: block;
  }

  .title {
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .help {
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
    overflow-wrap: anywhere;
  }

  .mono,
  code {
    font-family: var(--sw-mono);
  }

  code {
    padding: 1px 5px;
    border-radius: 4px;
    background: var(--sw-raised);
    font-size: 0.92em;
    color: var(--sw-text);
  }

  .control {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
  }

  .val {
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
    white-space: nowrap;
  }

  .amount {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  .amount .nf-field {
    width: 76px;
    text-align: right;
  }

  .tag {
    display: inline-block;
    margin-left: 8px;
    padding: 1px 6px;
    border-radius: 4px;
    box-shadow: inset 0 0 0 1px rgba(217, 164, 65, 0.55);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    vertical-align: 1px;
    color: var(--sw-slow);
  }

  .none {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  @media (max-width: 699px) {
    .row {
      flex-wrap: wrap;
      gap: var(--sw-4) var(--sw-5);
      padding: 11px 14px;
    }

    .row.sub {
      padding-left: 22px;
    }

    .control {
      margin-left: auto;
    }
  }

  @media (pointer: coarse) {
    .row {
      min-height: var(--sw-hit-touch);
    }

    .nf-btn,
    .nf-field,
    .nf-select {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
