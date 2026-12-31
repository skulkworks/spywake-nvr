<!--
  Add a Place… and Edit… on Settings → Backup: a folder on another disk or a network drive, its name, and whether events
  are copied there. The server looks at a new folder before it stores anything, which can take a while when the disk is
  asleep, and its refusal is said in words. Stop Using This Folder… asks first and leaves the copies where they are.

  An edit saves only what the person changed (`ItemWriter`). When the place was changed on another device meanwhile,
  nothing is saved and the fields show what the server has now.
-->
<script lang="ts">
  import './notifications.css';
  import { onDestroy, untrack } from 'svelte';
  import type { BackupPlace, BackupPlaceStatus } from '../../lib/sw/api';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { create, sameValue, type EngineContext, type FieldKey, type Item, type ItemWriter } from './engine';
  import { DEFAULT_KEEP_DAYS, FOLDER, placeRefusal, suggestedName } from './event-backup';
  import { CHANGED_WHILE_EDITING, DELETED_ELSEWHERE, UNCONFIRMED, type RowLine as Line } from './lines';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import { onLinux } from './server-kind';
  import SheetOffline from './SheetOffline.svelte';

  let { id = null, writer = null, status = null, scope, context, onclose }: {
    /** Edit: the place, with the page's writer for it and how it is doing. */
    id?: string | null;
    writer?: ItemWriter<BackupPlace> | null;
    status?: BackupPlaceStatus | null;
    scope: Scope;
    context: EngineContext;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const { connection, recorder } = session;
  const sheet = untrack(() => scope);
  const editing = untrack(() => writer);
  let baseline = editing?.begin() ?? null;
  const start = baseline?.value ?? null;
  let name = $state(start?.name ?? '');
  let directory = $state(start?.settings.directory ?? '');
  let copies = $state(start?.enabled ?? true);
  let busy = $state(false);
  let line = $state.raw<Line | null>(null);
  let stopping = $state(false);
  /** One for the whole attempt: saving again after a lost answer is the same place. */
  const newId = untrack(() => id) ?? crypto.randomUUID();

  const folder = $derived(directory.trim());
  const suggested = $derived(suggestedName(directory).slice(0, 64));
  const named = $derived(name.trim() || (editing ? '' : suggested));
  const valid = $derived(folder.startsWith('/') && named !== '' && named.length <= 64);
  const moved = $derived(editing !== null && folder !== (start?.settings.directory ?? ''));

  const stopFollowing = sheet.onEnd(() => onclose());
  onDestroy(() => {
    stopFollowing();
    sheet.end();
  });

  function show(value: BackupPlace) {
    name = value.name;
    directory = value.settings.directory ?? '';
    copies = value.enabled;
  }

  /** What an unfinished write leaves in the sheet. */
  const unclear: Line = { tone: 'bad', text: `${UNCONFIRMED} Close this to see what the server has.` };

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !valid) return;
    busy = true;
    line = null;
    try {
      if (editing && baseline) await saveEdit(editing, baseline.value);
      else await add();
    } finally {
      busy = false;
    }
  }

  async function add() {
    const body: BackupPlace = { name: named, enabled: copies, kind: FOLDER, settings: { directory: folder, keep_days: DEFAULT_KEEP_DAYS } };
    const read = (result: Awaited<ReturnType<typeof session.client.backupPlace>>) =>
      (result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result);
    const made = await create<BackupPlace>(context, {
      target: { key: `backup-place/${newId}`, href: '/settings/backup', setting: 'Place for copies', name: body.name },
      confirms: (value) => sameValue(value, body),
      put: async (signal) => read(await session.client.putBackupPlace(newId, body, { create: true }, signal)),
      read: async (signal) => read(await session.client.backupPlace(newId, signal)),
    });
    if (!sheet.alive) return;
    if (made.kind === 'refused') line = { tone: 'bad', text: placeRefusal(made) };
    else if (made.kind === 'unclear' && (made.observed === null || made.observed === 'gone')) line = { tone: 'bad', text: made.observed ? 'The server didn’t add it. Try again.' : UNCONFIRMED };
    else onclose();
  }

  async function saveEdit(own: ItemWriter<BackupPlace>, before: BackupPlace) {
    const wanted = { name: named, directory: folder, enabled: copies };
    const fields: FieldKey[] = [];
    if (wanted.name !== before.name) fields.push('name');
    if (wanted.directory !== before.settings.directory) fields.push('settings.directory');
    if (wanted.enabled !== before.enabled) fields.push('enabled');
    if (!fields.length) {
      onclose();
      return;
    }
    const outcome = await own.save(baseline!, {
      fields, review: true,
      apply: (value) => ({
        ...value,
        ...(fields.includes('name') ? { name: wanted.name } : {}),
        ...(fields.includes('enabled') ? { enabled: wanted.enabled } : {}),
        ...(fields.includes('settings.directory') ? { settings: { ...value.settings, directory: wanted.directory } } : {}),
      }),
    });
    if (!sheet.alive) return;
    if (outcome.kind === 'refused') line = { tone: 'bad', text: placeRefusal(outcome) };
    else if (outcome.kind === 'unclear') line = unclear;
    else if (outcome.kind === 'gone') line = { tone: 'slow', text: DELETED_ELSEWHERE };
    else if (outcome.kind === 'review' || outcome.kind === 'conflict') changedElsewhere(own, outcome.current);
    else onclose();
  }

  function changedElsewhere(own: ItemWriter<BackupPlace>, current: Item<BackupPlace> | null) {
    if (current) own.observe(current);
    baseline = own.begin();
    show(baseline.value);
    line = { tone: 'slow', text: `${CHANGED_WHILE_EDITING} Nothing was saved. This is what the server has now.` };
  }

  async function stopUsing() {
    if (busy || !editing || !baseline) return;
    busy = true;
    line = null;
    try {
      const outcome = await editing.remove(baseline);
      if (!sheet.alive) return;
      if (outcome.kind === 'conflict') {
        stopping = false;
        changedElsewhere(editing, outcome.current);
      } else if (outcome.kind === 'refused') {
        line = { tone: 'bad', text: placeRefusal(outcome) };
      } else if (outcome.kind === 'unclear') {
        line = unclear;
      } else {
        onclose();
      }
    } finally {
      busy = false;
    }
  }
</script>

<SettingsDialog title={editing ? 'Edit Place' : 'Another disk or a network folder'} name="backup-place" onclose={() => { if (stopping) stopping = false; else onclose(); }}>
  {#if $connection.down}<SheetOffline />{/if}
  {#if stopping}
    <div class="text" data-place-stop>
      <p><b>Stop using this folder?</b></p>
      <p>No more events are copied there, and the server deletes nothing in it any more.{#if status?.stored_events}{' '}The {status.stored_events === 1 ? 'copy' : `${status.stored_events.toLocaleString('en-GB')} copies`} in it stay{status.stored_events === 1 ? 's' : ''} until you delete {status.stored_events === 1 ? 'it' : 'them'}.{/if}</p>
    </div>
    {#if line}<RowLine {line} />{/if}
    <div class="nf-buttons" data-sheet-buttons>
      <button type="button" class="nf-btn" data-autofocus onclick={() => { stopping = false; line = null; }}>Cancel</button>
      <button type="button" class="nf-btn nf-danger" disabled={busy || $connection.down} onclick={stopUsing} data-place-stop-confirm>Stop Using This Folder</button>
    </div>
  {:else}
    <form onsubmit={save} data-place-form={editing ? 'edit' : 'add'}>
      <label class="field">
        <span>Folder</span>
        <input class="nf-field mono" type="text" bind:value={directory} oninput={() => { line = null; }} autocomplete="off" autocapitalize="off" spellcheck="false"
          placeholder={onLinux($recorder?.info.capabilities) ? '/mnt/…' : '/Volumes/…'} data-autofocus data-place-directory />
      </label>
      <p class="nf-note">{moved
        ? 'Only for a folder you moved, with its copies in it. For a new one, add another place.'
        : 'Its full path on the server’s computer, on another disk than the recordings. The server makes a folder of its own in it and leaves everything else there alone.'}</p>
      <label class="field">
        <span>Name</span>
        <input class="nf-field" type="text" bind:value={name} maxlength="64" autocomplete="off" spellcheck="false" placeholder={suggested || 'Backup disk'} data-place-name />
      </label>
      {#if editing}
        <label class="switch">
          <span>Backup enabled<small>Off pauses it. The copies there stay until their time is over.</small></span>
          <span class="nf-switch-hit"><input type="checkbox" role="switch" class="nf-switch" bind:checked={copies} aria-label="Backup enabled" data-place-enabled /></span>
        </label>
      {/if}
      {#if busy && (!editing || moved)}<p class="nf-note" role="status">Looking at the folder. A disk that is asleep takes a moment.</p>{/if}
      {#if line}<RowLine {line} />{/if}
      <div class="nf-buttons" data-sheet-buttons>
        {#if editing}
          <button type="button" class="nf-btn nf-quiet nf-left" disabled={busy || $connection.down} onclick={() => { stopping = true; line = null; }} data-place-stop-open>Stop Using This Folder…</button>
        {/if}
        <button type="button" class="nf-btn" onclick={onclose}>Cancel</button>
        <button type="submit" class="nf-btn nf-main" disabled={busy || !valid || $connection.down} data-place-save>{editing ? 'Save' : 'Start Copying'}</button>
      </div>
    </form>
  {/if}
</SettingsDialog>

<style>
  .field {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    margin-top: var(--sw-5);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .field:first-child {
    margin-top: 0;
  }

  .mono {
    font-family: var(--sw-mono);
  }

  .switch {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-5);
    margin-top: var(--sw-6);
    font-size: var(--sw-size-small);
  }

  .switch small {
    display: block;
    margin-top: 2px;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .text {
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .text p {
    margin: 0 0 10px;
  }

  .text b {
    color: var(--sw-text);
  }
</style>
