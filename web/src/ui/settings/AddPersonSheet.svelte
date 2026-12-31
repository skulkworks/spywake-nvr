<!--
  Add Person: a name and a role. Saved as a create: `PUT /users/<new ID>` with
  `If-None-Match: *`, safe to send again with the same ID; an unclear outcome shows what the server has under that ID.
  Once made, their page opens, where an admin chooses what a viewer can see and signs in their first device.
-->
<script lang="ts">
  import type { Role } from '../../lib/sw/api';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { create, sameValue } from './engine';
  import { plainKey } from '../keys';
  import { useOwner } from './owner';
  import { actionLine, UNCONFIRMED } from './lines';
  import { ROLE_NAMES } from './people';
  import SheetOffline from './SheetOffline.svelte';
  import './people.css';

  let { onclose, onadded }: { onclose: () => void; onadded: (id: string) => void } = $props();

  const session = useSession();
  const owner = useOwner();
  const { connection } = session;

  /** The new person's ID, kept for Try Again: sending the same create again is safe. */
  const id = crypto.randomUUID();
  let name = $state('');
  let role = $state<Role>('viewer');
  let busy = $state(false);
  let line = $state<string | null>(null);
  const ready = $derived(name.trim() !== '' && !busy && !$connection.down);

  async function add() {
    if (!ready || !owner.canWrite()) return;
    busy = true;
    line = null;
    const body = { name: name.trim(), role, grants: [] };
    const outcome = await create(owner.engine, {
      target: { key: `user/${id}`, href: '/settings/people', pages: ['/settings/people', `/settings/people/${id}`], setting: 'New account', name: body.name },
      confirms: (user: import('../../lib/sw/api').User) => user.name === body.name && user.role === body.role && sameValue(user.grants ?? [], body.grants),
      put: (signal) => session.client.putUser(id, body, { create: true }, signal),
      read: (signal) => session.client.user(id, signal),
    });
    if (owner.closed) return;
    busy = false;
    if (outcome.kind === 'done' || outcome.kind === 'exists' || (outcome.kind === 'unclear' && outcome.observed && outcome.observed !== 'gone')) {
      onadded(id);
    } else if (outcome.kind === 'unclear') {
      line = `${UNCONFIRMED} They aren’t on the server now. Try again.`;
    } else if (outcome.kind === 'refused') {
      line = outcome.code === 'invalid_value' ? 'The server didn’t accept this name.' : actionLine(outcome, () => '')?.text ?? null;
    } else if (outcome.kind === 'stopped') {
      onclose();
    }
  }
</script>

<SettingsDialog title="Add Person" name="add-person" onclose={() => { if (!busy) onclose(); }}>
  {#if $connection.down}<SheetOffline />{/if}
  <p class="pp-text">Add someone who uses this server. Then choose what they can see and sign in their devices.</p>
  <label class="pp-field"><span>Name</span>
    <input class="pp-input" data-person-new-name bind:value={name} maxlength="256" data-autofocus
      onkeydown={(event) => { if (plainKey(event, 'Enter')) void add(); }} />
  </label>
  <label class="pp-field"><span>Role</span>
    <select class="pp-select" data-person-new-role bind:value={role}>
      <option value="viewer">{ROLE_NAMES.viewer}: sees only the cameras you choose</option>
      <option value="admin">{ROLE_NAMES.admin}: sees everything and changes settings</option>
    </select>
  </label>
  {#if line}<p class="pp-text bad" role="status" data-person-new-line>{line}</p>{/if}
  <div class="pp-buttons" data-sheet-buttons>
    <button type="button" class="pp-btn" disabled={busy} onclick={onclose}>Cancel</button>
    <button type="button" class="pp-btn main" data-person-add disabled={!ready} aria-busy={busy} onclick={add}>{busy ? 'Adding…' : 'Add Person'}</button>
  </div>
</SettingsDialog>

<style>
  .bad {
    color: #ef7b7b;
  }
</style>
