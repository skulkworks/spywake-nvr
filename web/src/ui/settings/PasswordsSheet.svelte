<!--
  After an import: one sheet asks for each login's password that the import left
  without one. Each is saved on its own, with its own outcome under it: a password goes only into its own login's
  update (`PUT /credentials/{id}`, through the settings writer, which keeps it out of every outcome and history), and the field
  is emptied once it is saved and whenever the sheet closes. Each row reads its login when the sheet opens and takes a
  password only once that read is in, so Save compares against what the person saw. Nothing here
  keeps, logs or shows a password.
-->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { get } from 'svelte/store';
  import type { Credential, ImportPassword } from '../../lib/sw/api';
  import { itemIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { credentialAdapter, loginChange, type Login } from './camera-writes';
  import { useSettings } from './context';
  import { answered, ItemWriter, type Item, type Outcome } from './engine';
  import { SAVING, UNCONFIRMED, type RowLine as Line } from './lines';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import { namesText } from '../words';
  import SheetOffline from './SheetOffline.svelte';
  import './notifications.css';

  let { logins, scope, cameraName, onclose }: {
    logins: readonly ImportPassword[];
    /** The sheet's own scope: what it sends stops when it closes. */
    scope: Scope;
    cameraName: (id: string) => string;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const { connection, access, entries } = session;
  const writable = $derived(!$connection.down && $access === 'current');

  /** What is typed, by login: in this sheet's memory only, emptied once saved and when the sheet goes. */
  let typed = $state<Record<string, string>>({});
  let lines = $state.raw<ReadonlyMap<string, Line>>(new Map());
  let saving = $state.raw<ReadonlySet<string>>(new Set());
  /** The newest version seen of each login (the mirror's, a read's or a refusal's), so a review saves against it. */
  const known = new Map<string, Item<Credential>>();
  /**
   * The user name each row shows, and the version it was read at when the sheet opened (null until that read is in: the
   * field is unavailable till then). A password is sent only with this user name at this version: a later read or a 412
   * that finds another user name or version clears the row's password and shows the login as it is now.
   */
  let shown = $state<Record<string, { readonly username: string; readonly version: number | null }>>(
    Object.fromEntries(untrack(() => logins).map((login) => [login.credential_id, { username: login.username, version: null }])));

  /** Reads a login and binds its row to that version and user name. */
  async function bind(id: string) {
    say(id, null);
    const pending = settings.engine.writeSession?.().pendingAt('', [`credential/${id}`]);
    if (pending) await pending;
    if (!scope.alive) return;
    const read = await answered((signal) => session.client.credential(id, signal), undefined, scope.signal);
    if (!scope.alive) return;
    if (read.ok) {
      const item = { version: read.value.version, value: { name: read.value.value.name, username: read.value.value.username } };
      const newest = mirrored(id);
      const bound = newest && newest.version > item.version ? newest : item;
      known.set(id, bound);
      shown[id] = { username: bound.value.username, version: bound.version };
    } else if (read.kind === 'api' && read.status === 404) {
      say(id, lineFor({ kind: 'gone' }));
    } else {
      say(id, { tone: 'bad', text: 'Couldn’t read this login from the server, so its password can’t be entered yet.', action: { label: 'Try Again', kind: 'try-again' } });
    }
  }
  for (const login of untrack(() => logins)) void bind(login.credential_id);

  onDestroy(() => {
    typed = {};
    scope.end();
  });

  function mirrored(id: string): Item<Login> | null {
    const fromMirror = itemIn(get(entries), 'credential', id);
    const seen = known.get(id) ?? null;
    return fromMirror && (!seen || fromMirror.version >= seen.version) ? fromMirror : seen;
  }

  function say(id: string, line: Line | null) {
    const next = new Map(lines);
    if (line) next.set(id, line);
    else next.delete(id);
    lines = next;
  }

  function lineFor(outcome: Outcome<Login>): Line | null {
    switch (outcome.kind) {
      case 'saved': return { tone: 'info', text: 'Saved. Its cameras use it from now on.' };
      case 'review':
      case 'conflict': return { tone: 'slow', text: 'This login changed on another device a moment ago, so its password wasn’t saved. Enter it again.' };
      case 'gone': return { tone: 'slow', text: 'This login isn’t on the server any more, so there’s nothing to save.' };
      // Fixed words: a refusal's own message could repeat what it was sent.
      case 'refused': return { tone: 'bad', text: 'The server didn’t accept this password. Check it and save it again.' };
      case 'unclear': return { tone: 'bad', text: `${UNCONFIRMED} Save it again to be sure.` };
      default: return null;
    }
  }

  /** The login changed since this row showed it: its password is cleared, and the row shows it as it is now. */
  function changed(id: string, item: Item<Login> | null) {
    typed[id] = '';
    const before = shown[id];
    if (!item) {
      shown[id] = { username: before.username, version: null };
      say(id, { tone: 'slow', text: 'This login changed on another device a moment ago, so its password wasn’t saved. Enter it again.' });
      return;
    }
    shown[id] = { username: item.value.username, version: item.version };
    say(id, item.value.username !== before.username
      ? { tone: 'slow', text: `This login changed on another device: its user name is now ${item.value.username}. Enter the password for that user name.` }
      : { tone: 'slow', text: 'This login changed on another device a moment ago, so its password wasn’t saved. Enter it again.' });
  }

  async function save(login: ImportPassword) {
    const id = login.credential_id;
    const password = typed[id] ?? '';
    if (password === '' || shown[id].version === null || saving.has(id) || !writable || !scope.alive) return;
    saving = new Set([...saving, id]);
    say(id, { tone: 'info', text: SAVING });
    const context = scope.context(settings.engine);
    try {
      let item = mirrored(id);
      if (!item) {
        const read = await answered((signal) => session.client.credential(id, signal), undefined, scope.signal);
        if (!scope.alive) return;
        if (read.ok) item = { version: read.value.version, value: { name: read.value.value.name, username: read.value.value.username } };
        else if (read.kind === 'api' && read.status === 404) return say(id, lineFor({ kind: 'gone' }));
        else return say(id, { tone: 'bad', text: 'Couldn’t read this login from the server, so its password wasn’t saved. Try again.' });
      }
      // Only for the user name this row shows, at the version it was bound to.
      const seen = shown[id];
      if (item.value.username !== seen.username || item.version !== seen.version) return changed(id, item);
      const writer = new ItemWriter<Login>(credentialAdapter(session.client, id, () => mirrored(id)), context, item);
      const outcome = await writer.save(writer.begin(), loginChange(seen.username, password));
      if (!scope.alive) return;
      if (outcome.kind === 'saved') {
        known.set(id, { version: outcome.item.version, value: { name: outcome.item.value.name, username: outcome.item.value.username } });
        shown[id] = { username: outcome.item.value.username, version: outcome.item.version };
        typed[id] = '';
      } else if (outcome.kind === 'review' || outcome.kind === 'conflict') {
        const current = outcome.current ?? null;
        if (current) known.set(id, { version: current.version, value: { name: current.value.name, username: current.value.username } });
        return changed(id, current ? { version: current.version, value: { name: current.value.name, username: current.value.username } } : null);
      }
      say(id, lineFor(outcome));
    } finally {
      const next = new Set(saving);
      next.delete(id);
      saving = next;
    }
  }

  function close() {
    typed = {};
    onclose();
  }

  const cameraWords = (login: ImportPassword) => (login.camera_ids.length
    ? `${namesText(login.camera_ids.map(cameraName))} ${login.camera_ids.length === 1 ? 'connects' : 'connect'} with it.`
    : 'No camera uses it yet.');
</script>

<SettingsDialog title="Enter camera passwords" name="passwords" onclose={close}>
  {#if $connection.down}<SheetOffline />{/if}
  <p class="lead">The import is done. These logins have no password on this server yet, so their cameras can’t connect until each is entered. Each is saved on its own.</p>
  <div class="group">
    {#each logins as login (login.credential_id)}
      {@const id = login.credential_id}
      <form class="login" data-password-login={id} onsubmit={(event) => { event.preventDefault(); void save(login); }}>
        <label class="label" for="password-{id}">
          <span class="title">{login.name}</span>
          <span class="help">User name {shown[id].username}. {cameraWords(login)}</span>
        </label>
        <div class="entry">
          <input id="password-{id}" class="nf-field" type="password" autocomplete="new-password" spellcheck="false"
            aria-label="Password for {login.name}" bind:value={typed[id]} disabled={saving.has(id) || shown[id].version === null} data-password-field={id} />
          <button type="submit" class="nf-btn" disabled={!writable || saving.has(id) || shown[id].version === null || !(typed[id] ?? '')} data-password-save={id}>Save</button>
        </div>
        <!-- Saving… and Saved. aren't problems, so they go without RowLine's warning mark. -->
        {#if lines.get(id)?.tone === 'info'}<p class="said" role="status" data-row-line="info">{lines.get(id)?.text}</p>
        {:else if lines.get(id)}<RowLine line={lines.get(id)!} onaction={() => void bind(id)} />{/if}
      </form>
    {/each}
  </div>
  <p class="hint">A password left out can be entered later on its camera’s page, under Connection.</p>
  <div class="buttons" data-sheet-buttons>
    <button type="button" class="nf-btn nf-main" data-dialog-cancel onclick={close}>Done</button>
  </div>
</SettingsDialog>

<style>
  .lead {
    margin: 0 0 var(--sw-5);
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .group {
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-card);
    overflow: hidden;
  }

  .login {
    margin: 0;
    padding: 12px 14px;
  }

  .login + .login {
    border-top: 1px solid var(--sw-hairline);
  }

  .label,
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
  }

  .entry {
    display: flex;
    gap: var(--sw-4);
    margin-top: var(--sw-4);
  }

  .said {
    margin: var(--sw-3) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .hint {
    margin: var(--sw-4) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-3);
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    margin-top: var(--sw-6);
  }

  @media (pointer: coarse) {
    .nf-btn,
    .nf-field {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
