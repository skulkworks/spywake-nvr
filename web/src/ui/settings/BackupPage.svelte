<!--
  Settings → Backup, at /settings/backup: copies of events on another
  disk or a network drive, and in the owner's own online storage.

  - **With no place yet:** what it is for, Choose Folder…, and Set Up… for online storage.
  - **Where copies go:** each place with its folder or bucket, the size of its copies and how it is doing in words, Edit…,
    and what can be done when it isn't working: Try Again, Make a New Folder when the server's own is gone from the disk,
    Change Key… or Make a Key… for online storage. Once something has waited for a day, a banner says so over the page.
  - **What is copied:** the kinds of event as chips and the cameras, saved at once.
  - **How long:** the days for each place, saved at once.
  - **Uploading** and **Your backup key**, with online storage: the most uploads may use, which video is sent, and a new key.

  A place of a kind this page doesn't know is listed with its name and its state only. The places and settings come from the admin mirror,
  how they are doing from the `/status` feed. The words are in `event-backup.ts` and `online-store.ts`.
-->
<script lang="ts">
  import './notifications.css';
  import { untrack } from 'svelte';
  import { get } from 'svelte/store';
  import type { BackupPlace, BackupPlaceSettings, BackupPlaceStatus, BackupSettings } from '../../lib/sw/api';
  import { itemIn } from '../mirror-items';
  import { BACKUP_SOUND_HELP, BACKUP_SOUND_TITLE, RECORDED_SOUND_CAPABILITY } from '../recorded-sound';
  import { useSession } from '../session-context';
  import { namesText } from '../words';
  import AmountSheet from './AmountSheet.svelte';
  import BackupKeyStep from './BackupKeyStep.svelte';
  import BackupPlaceSheet from './BackupPlaceSheet.svelte';
  import BackupStoreSheet from './BackupStoreSheet.svelte';
  import ClassChips from './ClassChips.svelte';
  import { useSettings } from './context';
  import { action, ItemWriter, type Change, type Item } from './engine';
  import {
    bannerWords, camerasChange, chipChange, copiedChips, copiesSound, copySoundChange, DEFAULT_KEEP_DAYS, FOLDER, keepChange, keepChoices, keepWords, LEDE, LEDE_START,
    MAX_KEEP_DAYS, momentWords, NEVER_WAITS, nothingChosen, pauseChange, placeLines, placeTag, sayCopied, type Now, type PlaceLine,
  } from './event-backup';
  import { backupPlaces, LOOK_MS, placeAdapter, settingsAdapter } from './event-backup-data';
  import { NOT_ANSWERING, type RowLine as Line } from './lines';
  import type { SectionPageProps } from './pages';
  import { saveRow } from './people';
  import {
    bareAddress, limitChange, limitChoices, limitOf, limitWords, MAX_LIMIT, ONLINE, ONLINE_CAPABILITY, videoChange, videoWords,
  } from './online-store';
  import PickList from './PickList.svelte';
  import RowLine from './RowLine.svelte';
  import { usePage, type Scope } from './scope';
  import SettingsDialog from '../SettingsDialog.svelte';
  import SectionPage from './SectionPage.svelte';
  import { onLinux } from './server-kind';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import { bytesText } from './storage';
  import { statusFeedFor } from './storage-data';

  let { section }: SectionPageProps = $props();

  const session = useSession();
  const settings = useSettings();
  const { entries, recorder, catalog, connection } = session;
  const feed = statusFeedFor(session);
  const page = usePage();
  const context = () => ({ ...page.current().context(settings.engine), timeoutMs: LOOK_MS });
  const canWrite = () => settings.canWrite() && page.current().alive;

  const linux = $derived(onLinux($recorder?.info.capabilities));
  const now = $derived.by((): Now => {
    void $feed;
    return { nowUs: session.serverNowUs(), zone: $recorder?.info.timezone ?? 'UTC' };
  });
  const cameraName = (id: string) => $catalog?.find((camera) => camera.id === id)?.name ?? null;
  const online = $derived($recorder?.info.capabilities.includes(ONLINE_CAPABILITY) ?? false);
  const places = $derived(backupPlaces($entries));
  const stores = $derived(places.filter(({ item }) => item.value.kind === ONLINE));
  const kept = $derived(places.filter(({ item }) => item.value.kind === FOLDER || item.value.kind === ONLINE));
  /** Whether there is a backup key isn't known before the server's first look: setting up waits for it. */
  const knowsKey = $derived($feed.status?.backup != null);
  const keyMadeUs = $derived($feed.status?.backup?.key_made_us ?? null);
  const statuses = $derived(new Map(($feed.status?.backup?.places ?? []).map((status) => [status.id, status])));
  const statusOf = (id: string): BackupPlaceStatus | null => statuses.get(id) ?? null;
  const banners = $derived(places.flatMap(({ id, item }) => {
    const words = bannerWords(item.value.name, statusOf(id), now, { linux, kind: item.value.kind });
    return words ? [{ id, ...words }] : [];
  }));

  // --- What is copied, saved at once ---------------------------------------------------------------------------------
  let copying = $state.raw<BackupSettings | null>(null);
  let copyingLine = $state.raw<Line | null>(null);
  let lastCopying: Change<BackupSettings> | null = null;
  let soundLine = $state.raw<Line | null>(null);
  const recordsSound = $derived($recorder?.info.capabilities.includes(RECORDED_SOUND_CAPABILITY) ?? false);
  const mirroredSettings = $derived(itemIn($entries, 'backup'));
  let settingsWriter: { readonly scope: Scope; readonly writer: ItemWriter<BackupSettings> } | null = null;
  function copyingWriter() {
    const scope = page.current();
    if (settingsWriter?.scope !== scope) {
      const mirrored = () => itemIn(get(entries), 'backup');
      settingsWriter = { scope, writer: new ItemWriter<BackupSettings>(settingsAdapter(session.client, mirrored), context(), mirrored()) };
    }
    return settingsWriter.writer;
  }
  $effect(() => {
    if (!mirroredSettings) return;
    const writer = copyingWriter();
    writer.observe(mirroredSettings);
    copying = writer.shown?.value ?? null;
  });
  function changeCopying(change: Change<BackupSettings>) {
    if (!canWrite()) return;
    lastCopying = change;
    const writer = copyingWriter();
    void saveRow(writer, change, { say: sayCopied, line: (line) => { copyingLine = line; }, changed: () => { copying = writer.shown?.value ?? copying; } });
  }
  function changeSound(on: boolean, retry = false) {
    if (!canWrite()) return;
    const writer = copyingWriter();
    void saveRow(writer, { ...copySoundChange(on), retry }, {
      say: (value) => (copiesSound(value) ? 'on' : 'off'), line: (line) => { soundLine = line; }, changed: () => { copying = writer.shown?.value ?? copying; },
    });
  }

  // --- Places --------------------------------------------------------------------------------------------------------
  type PlaceWriter = { readonly scope: Scope; readonly writer: ItemWriter<BackupPlace> };
  const writers = new Map<string, PlaceWriter>();
  function writerFor(id: string): ItemWriter<BackupPlace> {
    const scope = page.current();
    const known = writers.get(id);
    if (known?.scope === scope) return known.writer;
    const mirrored = (): Item<BackupPlace> | null => itemIn(get(entries), 'backup_place', id);
    const writer = new ItemWriter<BackupPlace>(placeAdapter(session.client, id, mirrored), context(), mirrored());
    writers.set(id, { scope, writer });
    return writer;
  }
  /** A row's last line, by place and setting. */
  let placeRowLines = $state.raw<Readonly<Record<string, Line | null>>>({});
  let shownSettings = $state.raw<Readonly<Record<string, BackupPlaceSettings | undefined>>>({});
  const lastChanges = new Map<string, { readonly change: Change<BackupPlace>; readonly say: (value: BackupPlace) => string }>();
  $effect(() => {
    const held = places;
    untrack(() => {
      const ids = new Set(held.map(({ id }) => id));
      for (const id of writers.keys()) if (!ids.has(id)) writers.delete(id);
      for (const { id, item } of held) writerFor(id).observe(item);
      shownSettings = Object.fromEntries(held.map(({ id }) => [id, writerFor(id).shown?.value.settings]));
    });
  });
  type PlaceSetting = 'keep' | 'limit' | 'video' | 'pause';
  function savePlace(id: string, setting: PlaceSetting, change: Change<BackupPlace>, say: (value: BackupPlace) => string, retry = false) {
    if (!canWrite()) return;
    const row = `${id}/${setting}`;
    lastChanges.set(row, { change, say });
    const writer = writerFor(id);
    void saveRow(writer, { ...change, retry }, {
      say,
      line: (line) => { placeRowLines = { ...placeRowLines, [row]: line }; },
      changed: () => { shownSettings = { ...shownSettings, [id]: writer.shown?.value.settings }; },
    });
  }
  function savePlaceAgain(id: string, setting: PlaceSetting) {
    const last = lastChanges.get(`${id}/${setting}`);
    if (last) savePlace(id, setting, last.change, last.say, true);
  }
  const saveKeep = (id: string, days: number) => savePlace(id, 'keep', keepChange(days), (value) => keepWords(value.settings.keep_days ?? DEFAULT_KEEP_DAYS));
  const savePause = (id: string, paused: boolean) => savePlace(id, 'pause', pauseChange(paused), (value) => (value.enabled ? 'Resumed.' : 'Paused.'));
  const saveLimit = (id: string, mbit: number) => savePlace(id, 'limit', limitChange(mbit), (value) => limitWords(limitOf(value.settings)));

  /** Places being tried again, and what came of asking. */
  let trying = $state.raw<ReadonlySet<string>>(new Set());
  let tryLines = $state.raw<Readonly<Record<string, Line | null>>>({});
  async function tryAgain(id: string, newFolder = false) {
    if (!canWrite() || trying.has(id)) return;
    trying = new Set([...trying, id]);
    tryLines = { ...tryLines, [id]: null };
    const outcome = await action(page.current().context(settings.engine), (key, signal) => session.client.tryBackupPlace(id, newFolder, key, signal));
    if (outcome.kind === 'unclear' || outcome.kind === 'refused') tryLines = { ...tryLines, [id]: { tone: 'bad', text: NOT_ANSWERING } };
    // The place takes its turn in a moment: its state is read once it has.
    setTimeout(() => {
      feed.refresh();
      trying = new Set([...trying].filter((each) => each !== id));
    }, 2_500);
  }

  // --- Sheets --------------------------------------------------------------------------------------------------------
  type Sheet =
    /** Which kind of place to add. */
    | { readonly kind: 'choose' }
    | { readonly kind: 'add' | 'add-store'; readonly scope: Scope }
    | { readonly kind: 'edit' | 'edit-store'; readonly id: string; readonly scope: Scope }
    | { readonly kind: 'key' }
    | { readonly kind: 'keep' | 'limit'; readonly id: string; readonly start: number };
  let sheet = $state.raw<Sheet | null>(null);
  const openFolder = () => { if (canWrite()) sheet = { kind: 'add', scope: page.current().child() }; };
  const openStore = () => { if (canWrite()) sheet = { kind: 'add-store', scope: page.current().child() }; };
  const openAdd = () => { if (online && canWrite()) sheet = { kind: 'choose' }; else openFolder(); };
  const openKey = () => { if (canWrite()) sheet = { kind: 'key' }; };
  const openEdit = (id: string, kind: string) => { if (canWrite()) sheet = { kind: kind === ONLINE ? 'edit-store' : 'edit', id, scope: page.current().child() }; };
  const closeSheet = () => {
    sheet = null;
    feed.refresh();
  };
</script>

{#snippet placeLine(line: PlaceLine)}
  <span class="line {line.tone}" data-place-line={line.tone}>
    {#if line.tone !== 'info'}
      <svg class="ic" viewBox="0 0 20 20" aria-hidden="true">
        {#if line.tone === 'good'}<path d="M4 10.5l4 4 8-9" />{:else}<path d="M10 3.5 17.5 16.5h-15z" /><path d="M10 8.5v3.5M10 14.3v.2" />{/if}
      </svg>
    {/if}
    <span>{line.text}</span>
  </span>
{/snippet}
{#snippet addAction()}
  <button type="button" class="nf-link" disabled={$connection.down} onclick={openAdd} data-place-add>Add a Place…</button>
{/snippet}

{#snippet kinds()}
  <SettingsRow id="backup-places" title="On another disk or a network folder"
    help="Ordinary video files anybody can open. A disk beside the server’s computer can be stolen with it.">
    {#snippet control()}<button type="button" class="nf-btn" disabled={$connection.down} onclick={openFolder} data-place-add>Choose Folder…</button>{/snippet}
  </SettingsRow>
  {#if online}
    <SettingsRow title="In your own online storage"
      help="Backblaze B2, Cloudflare R2 or anything that speaks S3. Copies are encrypted before they leave, and only you have the key. A burglar can’t take them.">
      {#snippet control()}<button type="button" class="nf-btn nf-main" disabled={$connection.down || !knowsKey} onclick={openStore} data-store-add>Set Up…</button>{/snippet}
    </SettingsRow>
  {/if}
{/snippet}

<SectionPage {section} description={places.length || !$entries ? LEDE : LEDE_START}>
  {#if !$entries}
    <p class="quiet">Loading…</p>
  {:else if !places.length}
    <SettingsGroup title="Keep copies" name="backup-start" footnote={NEVER_WAITS}>{@render kinds()}</SettingsGroup>
  {:else}
    {#each banners as banner (banner.id)}
      <div class="banner" role="status" data-backup-banner={banner.id}>
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M10 3.5 17.5 16.5h-15z" /><path d="M10 8.5v3.5M10 14.3v.2" /></svg>
        <p><b>{banner.lead}</b> {banner.text}</p>
      </div>
    {/each}

    <SettingsGroup title="Where copies go" name="backup-places" action={addAction} footnote={NEVER_WAITS}>
      {#each places as { id, item }, i (id)}
        {@const value = item.value}
        {@const status = statusOf(id)}
        {@const tag = placeTag(status)}
        <SettingsRow id={i === 0 ? 'backup-places' : undefined} title={value.name} stack>
          {#snippet badge()}{#if tag}<span class="tag" data-place-tag>{tag}</span>{/if}{/snippet}
          {#snippet detail()}
            {#if value.kind === FOLDER}
              <span class="where"><span class="mono">{status?.folder ?? value.settings.directory}</span> · ordinary files</span>
            {:else if value.kind === ONLINE}
              <span class="where"><span class="mono">{bareAddress(value.settings.endpoint)} · {value.settings.bucket}</span> · only your key opens them</span>
            {/if}
            {#each placeLines(status, now, cameraName, { linux, kind: value.kind, nothing: nothingChosen(copying) }) as line (line.text)}{@render placeLine(line)}{/each}
            {#if status?.state === 'failing'}
              <span class="act">
                <button type="button" class="nf-btn nf-small" disabled={$connection.down || trying.has(id)} onclick={() => void tryAgain(id)} data-place-try={id}>{trying.has(id) ? 'Trying…' : 'Try Again'}</button>
                {#if status.error === 'folder_gone'}
                  <button type="button" class="nf-btn nf-small" disabled={$connection.down || trying.has(id)} onclick={() => void tryAgain(id, true)} data-place-new-folder={id}>Make a New Folder</button>
                {:else if value.kind === ONLINE && (status.error === 'auth' || status.error === 'needs_credential')}
                  <button type="button" class="nf-btn nf-small" disabled={$connection.down} onclick={() => openEdit(id, ONLINE)} data-place-change-key={id}>Change Key…</button>
                {:else if value.kind === ONLINE && status.error === 'needs_key'}
                  <button type="button" class="nf-btn nf-small" disabled={$connection.down} onclick={openKey} data-place-make-key={id}>Make a Key…</button>
                {/if}
              </span>
              {#if status.error === 'folder_gone'}<span class="where">If another disk is connected in its place, connect the right one. If you deleted the folder, make a new one: what is still here is copied again.</span>{/if}
            {/if}
            {#if tryLines[id]}<RowLine line={tryLines[id]!} />{/if}
            {#if placeRowLines[`${id}/pause`]}<RowLine line={placeRowLines[`${id}/pause`]!} onaction={() => savePlaceAgain(id, 'pause')} />{/if}
          {/snippet}
          {#snippet control()}
            {#if status}<span class="val" data-place-size>{status.stored_bytes ? bytesText(status.stored_bytes) : value.kind === ONLINE && status.waiting_events ? 'None complete yet' : 'No copies'}</span>{/if}
            {#if value.kind === FOLDER || value.kind === ONLINE}
              <button type="button" class="nf-btn nf-small" disabled={$connection.down} onclick={() => savePause(id, value.enabled)} data-place-pause={id}>{value.enabled ? 'Pause' : 'Resume'}</button>
              <button type="button" class="nf-btn nf-small" disabled={$connection.down} onclick={() => openEdit(id, value.kind)} data-place-edit={id}>Edit…</button>
            {/if}
          {/snippet}
        </SettingsRow>
      {/each}
    </SettingsGroup>

    {#if copying}
      <SettingsGroup title="What is copied" name="backup-events" footnote="A change counts for events from now on and for those still waiting. Copies already made stay.">
        <SettingsRow id="backup-events" title="Events with" stack line={copyingLine} onlineaction={() => { if (lastCopying) changeCopying({ ...lastCopying, retry: true }); }}>
          {#snippet control()}
            <span class="chips"><ClassChips chips={copiedChips(copying!)} data="backup-class"
              onpress={(key) => changeCopying(chipChange(key, !copiedChips(copying!).find((chip) => chip.key === key)?.pressed))} /></span>
          {/snippet}
        </SettingsRow>
        <div class="cameras">
          <PickList title="Cameras" name="backup-cameras" summary={copying.cameras.length ? namesText(copying.cameras.map((id) => cameraName(id) ?? 'Removed camera')) : 'Every camera'}
            help={copying.cameras.length ? undefined : 'Including ones you add later.'}
            all="Every camera" options={($catalog ?? []).map((camera) => ({ id: camera.id, label: camera.name }))} picked={copying.cameras} gone="Removed camera"
            onchange={(ids) => changeCopying(camerasChange(ids))} />
        </div>
        {#if recordsSound}
          {@const sound = copiesSound(copying)}
          <SettingsRow id="backup-sound" title={BACKUP_SOUND_TITLE} help={BACKUP_SOUND_HELP} line={soundLine} onlineaction={() => changeSound(!sound, true)}>
            {#snippet control()}
              <label class="nf-switch-hit">
                <input type="checkbox" role="switch" class="nf-switch" aria-label={BACKUP_SOUND_TITLE} checked={sound} disabled={$connection.down} data-backup-sound
                  onchange={(event) => {
                    const on = event.currentTarget.checked;
                    event.currentTarget.checked = sound;
                    changeSound(on);
                  }} />
              </label>
            {/snippet}
          </SettingsRow>
        {/if}
      </SettingsGroup>
    {/if}

    {#if kept.length}
      <SettingsGroup title="How long" name="backup-keep" footnote={kept.some(({ item }) => item.value.kind === FOLDER)
        ? 'In a folder the server deletes older copies itself. When the disk is full, the oldest go earlier.' : undefined}>
        {#each kept as { id, item }, i (id)}
          {@const days = shownSettings[id]?.keep_days ?? item.value.settings.keep_days ?? DEFAULT_KEEP_DAYS}
          <SettingsRow id={i === 0 ? 'backup-keep' : undefined} title={places.length > 1 ? `Keep copies on “${item.value.name}” for` : 'Keep copies for'}
            help={item.value.kind === ONLINE ? 'The bucket deletes them, not the server: set the same number in its lifecycle rule.' : undefined}
            line={placeRowLines[`${id}/keep`]} onlineaction={() => savePlaceAgain(id, 'keep')}>
            {#snippet control()}
              <select class="nf-select" aria-label={`Keep copies on ${item.value.name} for`} value={String(days)} disabled={$connection.down} data-place-keep={id}
                onchange={(event) => {
                  const picked = event.currentTarget.value;
                  event.currentTarget.value = String(days);
                  if (picked === 'other') sheet = { kind: 'keep', id, start: days };
                  else saveKeep(id, Number(picked));
                }}>
                {#each keepChoices(days) as choice (choice)}<option value={String(choice)}>{keepWords(choice)}</option>{/each}
                <option value="other">Other…</option>
              </select>
            {/snippet}
          </SettingsRow>
        {/each}
      </SettingsGroup>
    {/if}

    {#if stores.length}
      <SettingsGroup title="Uploading" name="backup-upload" footnote="Pictures and the small video always go first, while the event is still going on.">
        {#each stores as { id, item }, i (id)}
          {@const held = shownSettings[id] ?? item.value.settings}
          {@const limit = limitOf(held)}
          {@const to = stores.length > 1 ? ` for “${item.value.name}”` : ''}
          <SettingsRow id={i === 0 ? 'backup-upload' : undefined} title={`Use at most${to}`} help="A tenth of this while somebody watches from away."
            line={placeRowLines[`${id}/limit`]} onlineaction={() => savePlaceAgain(id, 'limit')}>
            {#snippet control()}
              <select class="nf-select" aria-label={`Uploads to ${item.value.name} use at most`} value={String(limit)} disabled={$connection.down} data-place-limit={id}
                onchange={(event) => {
                  const picked = event.currentTarget.value;
                  event.currentTarget.value = String(limit);
                  if (picked === 'other') sheet = { kind: 'limit', id, start: Math.round(limit) };
                  else saveLimit(id, Number(picked));
                }}>
                {#each limitChoices(limit) as choice (choice)}<option value={String(choice)}>{limitWords(choice)}</option>{/each}
                <option value="other">Other…</option>
              </select>
            {/snippet}
          </SettingsRow>
          <SettingsRow title={`Video${to}`} help="The small one is enough to see what happened, and suits a slow line."
            line={placeRowLines[`${id}/video`]} onlineaction={() => savePlaceAgain(id, 'video')}>
            {#snippet control()}
              <select class="nf-select" aria-label={`Video sent to ${item.value.name}`} value={held.video ?? 'full'} disabled={$connection.down} data-place-video={id}
                onchange={(event) => {
                  const picked = event.currentTarget.value;
                  event.currentTarget.value = held.video ?? 'full';
                  savePlace(id, 'video', videoChange(picked), (value) => videoWords(value.settings.video));
                }}>
                {#each ['full', 'small'] as choice (choice)}<option value={choice}>{videoWords(choice)}</option>{/each}
              </select>
            {/snippet}
          </SettingsRow>
        {/each}
      </SettingsGroup>

      <SettingsGroup title="Your backup key" name="backup-key"
        footnote="To open a copy without this server, download “Open a backup.html” from the bucket with the event’s files, open it in a browser, and give it your key.">
        <SettingsRow id="backup-key" title="Opens the online copies"
          help={keyMadeUs === null ? 'There is none yet.' : `Made ${momentWords(keyMadeUs, now)}. Only you have it: the server can’t show it again.`}>
          {#snippet control()}<button type="button" class="nf-btn nf-small" disabled={$connection.down || !knowsKey} onclick={openKey} data-key-new>{keyMadeUs === null ? 'Make a Key…' : 'Make a New Key…'}</button>{/snippet}
        </SettingsRow>
      </SettingsGroup>
    {/if}
  {/if}
</SectionPage>

{#if sheet?.kind === 'add'}
  <BackupPlaceSheet scope={sheet.scope} context={context()} onclose={closeSheet} />
{:else if sheet?.kind === 'edit'}
  {@const open = sheet}
  {#key open.id}
    <BackupPlaceSheet id={open.id} writer={writerFor(open.id)} status={statusOf(open.id)} scope={open.scope} context={context()} onclose={closeSheet} />
  {/key}
{:else if sheet?.kind === 'add-store'}
  <BackupStoreSheet hasKey={keyMadeUs !== null} scope={sheet.scope} context={context()} onclose={closeSheet} />
{:else if sheet?.kind === 'edit-store'}
  {@const open = sheet}
  {#key open.id}
    <BackupStoreSheet id={open.id} writer={writerFor(open.id)} stored={statusOf(open.id)?.stored_events ?? 0} hasKey={keyMadeUs !== null}
      scope={open.scope} context={context()} onclose={closeSheet} />
  {/key}
{:else if sheet?.kind === 'choose'}
  <SettingsDialog title="Add a Place" name="backup-kind" onclose={() => { sheet = null; }}>
    <div class="nf-group">{@render kinds()}</div>
    <div class="nf-buttons" data-sheet-buttons><button type="button" class="nf-btn" onclick={() => { sheet = null; }}>Cancel</button></div>
  </SettingsDialog>
{:else if sheet?.kind === 'key'}
  <SettingsDialog title="Your backup key" name="backup-key" onclose={closeSheet}>
    <BackupKeyStep context={context()} again={keyMadeUs !== null} main="Use This Key" onconfirmed={closeSheet} oncancel={closeSheet} />
  </SettingsDialog>
{:else if sheet?.kind === 'limit'}
  {@const open = sheet}
  <AmountSheet title="Use at most" unit="Mb/s" help="The most that uploads may use of your line." start={open.start} max={MAX_LIMIT}
    onset={(mbit) => { sheet = null; saveLimit(open.id, mbit); }} onclose={() => { sheet = null; }} />
{:else if sheet?.kind === 'keep'}
  {@const open = sheet}
  <AmountSheet title="Keep copies for" unit="days" help="How many days copies are kept, up to ten years." start={open.start} max={MAX_KEEP_DAYS}
    onset={(days) => { sheet = null; saveKeep(open.id, days); }} onclose={() => { sheet = null; }} />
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

  .ic {
    width: 14px;
    height: 14px;
    flex: none;
    margin-top: 1px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .banner .ic {
    width: 18px;
    height: 18px;
    stroke: var(--sw-slow);
  }

  .where {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
    overflow-wrap: anywhere;
  }

  .mono {
    font-family: var(--sw-mono);
  }

  .line {
    display: flex;
    align-items: flex-start;
    gap: var(--sw-3);
    margin-top: var(--sw-3);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .line.good .ic {
    color: var(--sw-live);
  }

  .line.slow {
    color: var(--sw-slow);
  }

  .act {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-3);
    margin-top: var(--sw-4);
  }

  .val {
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
    white-space: nowrap;
  }

  .tag {
    display: inline-block;
    margin-left: 8px;
    padding: 1px 6px;
    border: 1px solid var(--sw-slow);
    border-radius: 4px;
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--sw-slow);
  }

  .chips :global(.chips) {
    margin-bottom: 0;
  }

  .cameras {
    border-top: 1px solid var(--sw-hairline);
  }

  .cameras :global(.nf-row) {
    padding: 10px var(--sw-6);
  }

  @media (max-width: 699px) {
    .cameras :global(.nf-row) {
      padding: 11px 14px;
    }
  }
</style>
