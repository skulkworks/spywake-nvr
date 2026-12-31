<!--
  Settings → Server, for admins:
  - **About:** the version, the address this browser reaches the server at, the time zone, the time
    format (24-hour or 12-hour, for every device: `TimeFormatRow`) and how long it has run.
  - **Health:** recording, storage, detection and the index, each with a dot and words from `/status` (Storage's
    shared poll); a problem links to its page. Recording has Restart…, which asks first, then says "Restarting…" until
    `/status` shows recording started again, and says plainly when that doesn't come (`restart.ts`).
  - **Backup:** the settings file, what it holds and the schema it exports by capability, Export… (a download of
    `GET /configuration`) and Import…, which shows the server's preview first (`backup.ts`, `ImportSheet`), then asks
    for the passwords the import left without one (`PasswordsSheet`).
  - **Set on the server's computer:** read-only, each with its command, and with `server.settings` its value.
  While the server isn't answering, the page keeps what it last showed under the banner and sends nothing.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { ImportPassword, ImportPreview, RemoteAccess as RemoteAccessStatus } from '../../lib/sw/api';
  import { describe } from '../../lib/sw/control';
  import { useSession } from '../session-context';
  import { checkFile, commitFile, IMPORT_MAX_BYTES, importSummary, type Checked, type ImportSummary } from './backup';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import { analysisAvailableFor, detectorNowOf } from './detection-item';
  import { answered } from './engine';
  import ImportSheet from './ImportSheet.svelte';
  import type { RowLine as Line } from './lines';
  import { codeParts, useCopy, useServerSettings } from './on-mac';
  import type { SectionPageProps } from './pages';
  import PasswordsSheet from './PasswordsSheet.svelte';
  import { Restart, restartLine as restartLineFor, type RestartState } from './restart';
  import RowLine from './RowLine.svelte';
  import RemoteAccess from './RemoteAccess.svelte';
  import { usePage, type Scope } from './scope';
  import SectionPage from './SectionPage.svelte';
  import { BACKUP_HELP, EXPORT_SCHEMA, exportFileName, healthRows, macRows, runningFor, SCHEMA_WORDS, TIME_ZONE_HELP, versionText } from './server';
  import { mirrorItems } from './notification-data';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import TimeFormatRow from './TimeFormatRow.svelte';
  import { statusFeedFor, storageLocations } from './storage-data';
  import './notifications.css';

  let { section, note }: SectionPageProps = $props();

  const session = useSession();
  const settings = useSettings();
  const { recorder, entries, catalog, health, connection, access } = session;
  const feed = statusFeedFor(session);
  const available = analysisAvailableFor(session);

  const page = usePage();
  const writable = $derived(!$connection.down && $access === 'current');

  const info = $derived($recorder?.info ?? null);
  const timeZone = $derived(info?.timezone ?? 'UTC');
  const status = $derived($feed.status);
  const locations = $derived(storageLocations($entries));
  const cameraName = (id: string) => $catalog?.find((camera) => camera.id === id)?.name ?? 'A camera';

  // --- Health ----------------------------------------------------------------------------------------------------
  const analysis = $derived(info?.capabilities.includes('analysis.v1') ?? false);
  const detector = $derived(analysis ? detectorNowOf($catalog, $health, $entries, $available) : null);
  const awayNames = $derived(locations.filter((location) => status?.storage.find((space) => space.id === location.id)?.mounted === false)
    .map((location) => location.item.value.name));
  let remoteStatus = $state.raw<RemoteAccessStatus | null>(null);
  const rows = $derived(healthRows({ status, awayNames, detector, analysis, remote: remoteStatus }));

  // --- Restart ---------------------------------------------------------------------------------------------------
  let restartState = $state.raw<RestartState>({ kind: 'idle' });
  let asking = $state(false);
  let restart: Restart | null = null;
  function confirmRestart() {
    asking = false;
    // One restart at a time: a second confirm while one is out does nothing.
    if (!settings.canWrite() || restartState.kind === 'restarting') return;
    restart?.end();
    const scope = page.current();
    restart = new Restart({
      context: scope.context(settings.engine),
      send: (key, signal) => session.client.recorderAction({ action: 'restart' }, key, signal),
      status: (signal) => session.client.status(signal),
      onchange: (state) => {
        restartState = state;
        // A newer start: Health shows it now, not at the next poll.
        if (state.kind === 'restarted') feed.refresh();
      },
    });
    void restart.start();
  }
  const restartLine = $derived(restartLineFor(restartState));

  // --- Set on the server's computer ----------------------------------------------------------------------------------------
  const serverSettings = useServerSettings(page);
  const { copied, copy } = useCopy();
  const mac = $derived(macRows($serverSettings, locations));

  const channels = mirrorItems(session, 'notification_channel');
  const emailReceivers = $derived([...$channels].filter(([, item]) => item.value.type === 'email')
    .sort(([, a], [, b]) => a.value.name.localeCompare(b.value.name)));
  const accountSender = $derived($serverSettings?.account_email_channel_id ?? '');
  let settingAccountSender = $state(false);
  let accountEmailLine = $state.raw<Line | null>(null);
  async function chooseAccountSender(select: HTMLSelectElement) {
    if (!settings.canWrite() || settingAccountSender || !$serverSettings) return;
    settingAccountSender = true;
    accountEmailLine = null;
    const next = select.value || null;
    const result = await session.client.setAccountEmail(next);
    if (result.ok) $serverSettings = { ...$serverSettings, account_email_channel_id: next };
    else select.value = accountSender;
    accountEmailLine = result.ok ? { tone: 'info', text: 'Account email sender saved.' } : { tone: 'bad', text: describe(result) };
    settingAccountSender = false;
  }

  // --- Export ------------------------------------------------------------------------------------------------------
  let exporting = $state(false);
  let backupLine = $state.raw<Line | null>(null);
  async function exportFile() {
    if (exporting || $connection.down) return;
    const scope = page.current();
    exporting = true;
    backupLine = null;
    const result = await answered((signal) => session.client.configuration(EXPORT_SCHEMA, signal), undefined, scope.signal);
    exporting = false;
    if (!scope.alive) return;
    if (!result.ok) {
      if (result.kind === 'api' && result.status === 403) void session.checkAccess();
      else backupLine = { tone: 'bad', text: `The settings file couldn’t be exported: ${describe(result).replace(/\.$/, '')}.` };
      return;
    }
    const url = URL.createObjectURL(new Blob([result.value], { type: 'application/toml' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = exportFileName(session.serverNowUs(), timeZone);
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  }

  // --- Import ------------------------------------------------------------------------------------------------------
  let picker: HTMLInputElement | undefined = $state();
  type Open = {
    readonly name: string;
    /** The file, in memory only while its sheet is open. */
    readonly body: string;
    readonly scope: Scope;
    /** The server's check of the file; null while it is being made. */
    readonly checked: Extract<Checked, { kind: 'preview' }> | null;
    readonly summary: ImportSummary | null;
    readonly busy: boolean;
    /** The server is checking the file: the preview, or Check Again's fresh one. */
    readonly checking: boolean;
    /** Replace Settings got no answer: it isn't known whether the file was imported until Check Again. */
    readonly unknown: boolean;
    /** The preview shown was made by Check Again after an unanswered import. */
    readonly rechecked: boolean;
    readonly line: Line | null;
  };
  let importing = $state.raw<Open | null>(null);
  let passwords = $state.raw<{ readonly logins: readonly ImportPassword[]; readonly scope: Scope; readonly added: ReadonlyMap<string, string> } | null>(null);
  const summaryOf = (preview: ImportPreview) => importSummary(preview, { cameraName, cameraCount: $catalog?.length ?? 0 });
  const unknownText = (name: string) => `No answer from the server, so it isn’t known whether “${name}” was imported.`;

  function checkedLine(checked: Checked): Line | null {
    switch (checked.kind) {
      case 'unreadable': return { tone: 'bad', text: checked.text };
      case 'failed': return { tone: 'bad', text: checked.text };
      case 'unanswered': return { tone: 'bad', text: 'No answer from the server, so the file wasn’t checked. Nothing was changed.' };
      default: return null;
    }
  }

  async function picked(event: Event & { currentTarget: HTMLInputElement }) {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = '';
    if (!file || importing || !settings.canWrite()) return;
    backupLine = null;
    if (file.size > IMPORT_MAX_BYTES) {
      backupLine = { tone: 'bad', text: 'This file is larger than a settings file can be (2 MB).' };
      return;
    }
    let body: string;
    try {
      body = await file.text();
    } catch {
      backupLine = { tone: 'bad', text: 'This file couldn’t be read.' };
      return;
    }
    // The sheet opens at once and says the server is checking: a preview with an estimate can take a minute.
    const scope = page.current().child();
    importing = { name: file.name, body, scope, checked: null, summary: null, busy: false, checking: true, unknown: false, rechecked: false, line: null };
    const checked = await checkFile(session.client, scope.context(settings.engine), body);
    if (!scope.alive || importing?.scope !== scope) return;
    if (checked.kind === 'preview') {
      importing = { ...importing, checked, summary: summaryOf(checked.preview), checking: false };
    } else {
      closeImport();
      backupLine = checkedLine(checked);
    }
  }

  function closeImport() {
    const open = importing;
    open?.scope.end();
    importing = null;
    // Closed while Replace Settings was out or unanswered: the row keeps saying it isn't known. The passwords can be
    // entered on each camera's page, as the passwords sheet says.
    if (open && (open.busy || open.unknown)) {
      backupLine = { tone: 'bad', text: `${unknownText(open.name)} Import the file again to see: one already imported changes nothing.` };
    }
  }

  /** Done, after Check Again found the file matches the server's settings now: nothing to import. */
  function doneImport() {
    const open = importing;
    if (!open) return;
    closeImport();
    backupLine = { tone: 'info', text: `“${open.name}” matches the server’s settings now.` };
  }

  async function replaceSettings() {
    const open = importing;
    if (!open?.checked || open.busy || open.checking || open.unknown || open.summary?.blocked || !settings.canWrite()) return;
    const checked = open.checked;
    importing = { ...open, busy: true, line: null };
    const done = await commitFile(session.client, open.scope.context(settings.engine), open.body, checked.match);
    if (importing?.scope !== open.scope) return;
    switch (done.kind) {
      case 'imported': {
        importing = null;
        open.scope.end();
        backupLine = { tone: 'info', text: `Imported “${open.name}”.` };
        const { preview } = checked;
        if (preview.passwords.length) {
          // A camera the file added may not be in the catalog yet: its name is the file's.
          const added = new Map(preview.changes.cameras.map((camera) => [camera.id, camera.name]));
          passwords = { logins: preview.passwords, scope: page.current().child(), added };
        }
        return;
      }
      case 'stale':
        if (done.next.kind === 'preview') {
          importing = { ...open, checked: done.next, summary: summaryOf(done.next.preview), busy: false, rechecked: false, line: null };
        } else {
          importing = { ...open, busy: false };
          closeImport();
          backupLine = checkedLine(done.next);
        }
        return;
      case 'unclear':
        // Only a fresh preview can say what the server has now: Replace Settings waits for Check Again.
        importing = { ...open, busy: false, unknown: true, line: { tone: 'bad', text: unknownText(open.name), action: { label: 'Check Again', kind: 'check-again' } } };
        return;
      case 'refused':
      case 'unreadable':
        importing = { ...open, busy: false, line: { tone: 'bad', text: done.text } };
        return;
      case 'stopped':
        return;
      default:
        importing = { ...open, busy: false };
    }
  }

  /** After an unanswered Replace Settings: a fresh preview against the server's settings now. */
  async function checkImportAgain() {
    const open = importing;
    if (!open?.unknown || open.checking || !settings.canWrite()) return;
    importing = { ...open, checking: true, line: null };
    const next = await checkFile(session.client, open.scope.context(settings.engine), open.body);
    if (importing?.scope !== open.scope) return;
    if (next.kind === 'preview') {
      importing = { ...open, checked: next, summary: summaryOf(next.preview), checking: false, unknown: false, rechecked: true, line: null };
    } else if (next.kind !== 'stopped') {
      importing = { ...open, checking: false, line: { tone: 'bad', text: unknownText(open.name), action: { label: 'Check Again', kind: 'check-again' } } };
    }
  }

  onDestroy(() => {
    restart?.end();
    importing?.scope.end();
  });
</script>

{#snippet help(text: string)}
  {#each codeParts(text) as { code, part }, i (i)}{#if code}<code>{part}</code>{:else}{part}{/if}{/each}
{/snippet}

<SectionPage {section}>
  {#if note}<p class="note" role="status" data-access-line>{note}</p>{/if}

  <SettingsGroup title="About" name="about">
    <SettingsRow id="version" title="Version">
      {#snippet control()}<span class="val" data-server-version>{info ? versionText(info.build) : ''}</span>{/snippet}
    </SettingsRow>
    <SettingsRow id="address" title="Address">
      {#snippet control()}<span class="val mono" data-server-address>{session.client.origin}</span>{/snippet}
    </SettingsRow>
    {#if $serverSettings?.certificate_sha256}
      {@const fingerprint = $serverSettings.certificate_sha256}
      <SettingsRow id="certificate-fingerprint" title="Certificate fingerprint (SHA-256)"
        help="Compare this fingerprint when an app asks you to check the server’s direct address.">
        {#snippet detail()}
          <span class="val mono">{fingerprint}</span>
        {/snippet}
        {#snippet control()}
          <button type="button" class="nf-btn nf-small" onclick={() => copy(fingerprint)}>
            {$copied === fingerprint ? 'Copied' : 'Copy fingerprint'}
          </button>
        {/snippet}
      </SettingsRow>
    {/if}
    <SettingsRow id="time-zone" title="Time zone" help={TIME_ZONE_HELP}>
      {#snippet control()}<span class="val" data-server-time-zone>{timeZone}</span>{/snippet}
    </SettingsRow>
    <TimeFormatRow />
    <SettingsRow id="running-for" title="Running for">
      {#snippet control()}<span class="val" data-server-running-for>{status ? runningFor(status.uptime_us) : 'Checking…'}</span>{/snippet}
    </SettingsRow>
  </SettingsGroup>

  <SettingsGroup name="account-email">
    <SettingsRow id="account-email" title="Send account emails with" line={accountEmailLine}>
      {#snippet control()}
        <select aria-label="Send account emails with" value={accountSender}
          disabled={!writable || settingAccountSender || !$serverSettings} onchange={(event) => chooseAccountSender(event.currentTarget)}>
          <option value="">None</option>
          {#each emailReceivers as [id, item] (id)}
            <option value={id}>{item.value.name}</option>
          {/each}
        </select>
      {/snippet}
    </SettingsRow>
  </SettingsGroup>

  <SettingsGroup title="Health" name="health">
    {#each rows as row (row.id)}
      {@const restarting = row.id === 'recording' && restartState.kind === 'restarting'}
      <SettingsRow id="health-{row.id}" title={row.title} help={row.help ?? undefined}
        line={row.id === 'recording' ? restartLine : null}
        onlineaction={row.id === 'recording' ? () => { void restart?.checkAgain(); } : undefined}>
        {#snippet control()}
          {#if restarting}
            <span class="state quiet" data-health={row.id} data-health-tone="quiet" aria-live="polite">Restarting…</span>
          {:else}
            <span class="state {row.tone}" data-health={row.id} data-health-tone={row.tone}>{row.label}</span>
          {/if}
          {#if row.link}<a class="nf-link" href={row.link.href} data-health-link={row.id}>{row.link.label}</a>{/if}
          {#if row.id === 'recording'}
            <button type="button" class="nf-btn nf-small" data-restart disabled={!writable || restarting} onclick={() => { if (restartState.kind !== 'restarting') asking = true; }}>Restart…</button>
          {/if}
        {/snippet}
      </SettingsRow>
    {/each}
  </SettingsGroup>

  <RemoteAccess {writable} online={!$connection.down} {copy} copied={$copied} bind:status={remoteStatus} />

  <SettingsGroup title="Settings file" name="settings-file">
    <div class="row" data-settings-row="settings-file">
      <span class="label">
        <span class="title">Export or import the server’s settings</span>
        <span class="help" data-backup-help>{BACKUP_HELP}</span>
        <span class="help" data-backup-schema={EXPORT_SCHEMA}>{SCHEMA_WORDS}</span>
        {#if backupLine}<RowLine line={backupLine} />{/if}
      </span>
      <span class="control">
        <button type="button" class="nf-btn nf-small" data-export disabled={$connection.down || exporting} onclick={exportFile}>Export…</button>
        <button type="button" class="nf-btn nf-small" data-import disabled={!writable || importing !== null} onclick={() => picker?.click()}>Import…</button>
        <input bind:this={picker} type="file" accept=".toml,application/toml,text/plain" hidden data-import-file onchange={picked} />
      </span>
    </div>
  </SettingsGroup>

  <SettingsGroup title="Set on the server’s computer" name="on-mac"
    footnote="Shown here so nobody has to look them up. They’re changed on the server’s computer with the spywake command.">
    {#each mac as row (row.id)}
      <div class="row" data-settings-row={row.id} data-on-mac={row.id}>
        <span class="label">
          <span class="title">{row.title}</span>
          <span class="help">{@render help(row.help)}</span>
        </span>
        <span class="control">
          {#if row.value !== null}<span class="val" class:mono={row.mono} data-on-mac-value>{row.value}</span>{/if}
          <button type="button" class="nf-btn nf-small" onclick={() => copy(row.command)} data-copy-command={row.command}>{$copied === row.command ? 'Copied' : 'Copy Command'}</button>
        </span>
      </div>
    {/each}
  </SettingsGroup>
</SectionPage>

{#if asking}
  <ConfirmSheet name="restart" title="Restart recording?" confirm="Restart" onconfirm={confirmRestart} oncancel={() => { asking = false; }}>
    <p>Every camera’s video is connected again. Footage has a short gap and live pictures pause until each camera answers. Nothing already recorded is lost.</p>
  </ConfirmSheet>
{/if}

{#if importing}
  <ImportSheet name={importing.name} summary={importing.summary} again={importing.checked?.again ?? false}
    busy={importing.busy} checking={importing.checking} unknown={importing.unknown} rechecked={importing.rechecked} line={importing.line}
    {timeZone} {cameraName} onconfirm={replaceSettings} oncancel={closeImport} onagain={checkImportAgain} ondone={doneImport} />
{/if}

{#if passwords}
  {@const added = passwords.added}
  <PasswordsSheet logins={passwords.logins} scope={passwords.scope} cameraName={(id) => $catalog?.find((camera) => camera.id === id)?.name ?? added.get(id) ?? 'A camera'}
    onclose={() => { passwords?.scope.end(); passwords = null; }} />
{/if}

<style>
  select {
    min-height: var(--sw-hit-pointer);
    background: var(--sw-raised);
    color: var(--sw-text);
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-control);
    padding: 0 var(--sw-3);
    font: inherit;
  }

  .note {
    margin: var(--sw-5) 0 0;
    padding: 10px 14px;
    border-radius: 10px;
    background: rgba(217, 164, 65, 0.1);
    box-shadow: inset 0 0 0 1px rgba(217, 164, 65, 0.35);
    font-size: var(--sw-size-small);
    color: var(--sw-text);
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

  .row:global([data-found]) {
    animation: found 2.4s var(--sw-ease-out);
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
    flex: 1 1 220px;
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

  /* A long value (a path, an address) wraps inside the row; Copy Command and the other buttons stay whole. */
  .control {
    flex: 0 1 auto;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
  }

  .control :global(.nf-btn) {
    flex: none;
    white-space: nowrap;
  }

  .val {
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
    white-space: nowrap;
  }

  .val.mono {
    min-width: 0;
    font-size: var(--sw-size-caption);
    white-space: normal;
    overflow-wrap: anywhere;
    text-align: right;
  }

  .state {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--sw-size-caption);
    white-space: nowrap;
    color: var(--sw-text-2);
  }

  .state::before {
    content: "";
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--sw-text-3);
  }

  .state.good::before {
    background: var(--sw-live);
  }

  .state.slow {
    color: var(--sw-slow);
  }

  .state.slow::before {
    background: var(--sw-slow);
  }

  .state.bad {
    color: var(--sw-bad);
  }

  .state.bad::before {
    background: var(--sw-bad);
  }

  .state.quiet::before {
    display: none;
  }

  @media (max-width: 699px) {
    .row {
      flex-wrap: wrap;
      gap: var(--sw-4) var(--sw-5);
      padding: 11px 14px;
    }

    /* As SettingsRow: the title and help keep a readable width, and a control too wide to sit beside them goes under. */
    .label {
      flex-basis: 160px;
    }

    .control {
      margin-left: auto;
      max-width: 100%;
    }

    .val.mono {
      text-align: left;
    }
  }

  @media (pointer: coarse) {
    .row {
      min-height: var(--sw-hit-touch);
    }

    .nf-btn {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
