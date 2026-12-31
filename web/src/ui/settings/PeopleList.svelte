<!--
  The People list: each person with their role and what they can see, opening their page;
  every signed-in device with Sign Out, this browser marked; integration keys with their cameras, when made and when
  they expire, and Revoke; Add Person…, New Key… and Sign In a New Device…. Everything is read from the session's
  mirror (`SessionStore.people`), so another admin's change shows at once. The list's sheets and requests belong to it:
  going to a person's page (a link, Back or Forward) closes them and drops their work.
-->
<script lang="ts">
  import type { PrincipalToken } from '../../lib/sw/api';
  import type { Held } from '../accounts';
  import { navigate } from '../router';
  import { useSession } from '../session-context';
  import AddPersonSheet from './AddPersonSheet.svelte';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import DeviceRows from './DeviceRows.svelte';
  import { revoke } from './engine';
  import { actionLine, type RowLine } from './lines';
  import NewKeySheet from './NewKeySheet.svelte';
  import { useOwner, type Confirmation } from './owner';
  import PairingSheet from './PairingSheet.svelte';
  import { devicesOf, keyHelp, personSummary, ROLE_NAMES, sortDevices, sortKeys, sortPeople } from './people';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import './people.css';

  let { section }: { section: Section } = $props();

  const session = useSession();
  const owner = useOwner();
  const { people, catalog, recorder, connection } = session;

  const me = $derived($recorder?.session.user_id ?? null);
  const everyone = $derived($people ? sortPeople($people.users.values()) : []);
  const devices = $derived($people ? sortDevices($people.devices.values(), $people.users, $recorder?.session.principal_id ?? null) : []);
  const keys = $derived($people ? sortKeys($people.keys.values()) : []);
  const timeZone = $derived($recorder?.info.timezone);

  let sheet = $state<'pairing' | 'key' | 'person' | null>(null);

  // Revoke a key: asks first; safe to repeat; gone already counts as done. Each confirmation has its own
  // lifetime: Cancel stops what it hasn't sent, a sent DELETE's outcome stays with its row, and a late
  // answer closes only its own confirmation.
  let revoking = $state.raw<{ readonly key: Held<PrincipalToken>; readonly confirmation: Confirmation; readonly busy: boolean } | null>(null);
  let keyLines = $state.raw<ReadonlyMap<string, RowLine>>(new Map());
  function askRevoke(key: Held<PrincipalToken>) {
    revoking?.confirmation.end();
    revoking = { key, confirmation: owner.confirmation(), busy: false };
  }
  function cancelRevoke() {
    revoking?.confirmation.end();
    revoking = null;
  }
  async function revokeKey() {
    const open = revoking;
    if (!open || !owner.canWrite() || !open.confirmation.alive) return;
    const { key, confirmation } = open;
    revoking = { ...open, busy: true };
    const outcome = await revoke(confirmation.engine, (signal) => session.client.revokeKey(key.id, signal));
    if (owner.closed) return;
    if (revoking?.confirmation === confirmation) {
      confirmation.end();
      revoking = null;
    }
    if (outcome.kind === 'stopped') return;
    const next = new Map(keyLines);
    const line = outcome.kind === 'gone' ? null : actionLine(outcome, () => 'it still working');
    if (line) next.set(key.id, line);
    else next.delete(key.id);
    keyLines = next;
  }
</script>

<SectionPage {section}>
  {#snippet actions()}
    <button type="button" class="pp-btn" data-settings-row="sign-in-device" data-people-pair disabled={$connection.down || !$people}
      onclick={() => { sheet = 'pairing'; }}>Sign In a New Device…</button>
  {/snippet}
  {#if !$people}
    <p class="quiet" role="status">Loading…</p>
  {:else}
    <div data-settings-row="people">
      <SettingsGroup title="People" name="people">
        {#snippet action()}
          <button type="button" class="pp-link" data-people-add disabled={$connection.down} onclick={() => { sheet = 'person'; }}>Add Person…</button>
        {/snippet}
        {#each everyone as person (person.id)}
          <SettingsRow id="person-{person.id}" href="/settings/people/{person.id}" title={person.value.name}
            help={personSummary(person.value, $catalog ?? [], devicesOf($people, person.id).length)}>
            {#snippet badge()}
              <span class="pp-tag" class:accent={person.value.role === 'admin'} data-role={person.value.role}>{ROLE_NAMES[person.value.role]}</span>{#if person.id === me}<span class="you">(you)</span>{/if}
            {/snippet}
          </SettingsRow>
        {/each}
      </SettingsGroup>
    </div>

    <div data-settings-row="devices">
      <SettingsGroup title="Devices" name="devices">
        <DeviceRows {devices} people={$people.users} />
      </SettingsGroup>
    </div>

    <div data-settings-row="keys">
      <SettingsGroup title="Integration keys" name="keys" footnote="A key lets another service watch cameras. It can never change settings.">
        {#snippet action()}
          <button type="button" class="pp-link" data-key-new disabled={$connection.down} onclick={() => { sheet = 'key'; }}>New Key…</button>
        {/snippet}
        {#each keys as key (key.id)}
          <SettingsRow id="key-{key.id}" title={key.value.name} line={keyLines.get(key.id) ?? null}
            help={keyHelp(key.value, $people.users.get(key.value.user_id)?.value.name ?? 'Someone removed', $catalog ?? [], session.serverNowUs(), timeZone)}>
            {#snippet control()}
              <button type="button" class="pp-btn" data-key-revoke={key.id} aria-label="Revoke {key.value.name}" disabled={$connection.down} onclick={() => askRevoke(key)}>Revoke</button>
            {/snippet}
          </SettingsRow>
        {:else}
          <p class="none" data-no-keys>No keys yet.</p>
        {/each}
      </SettingsGroup>
    </div>
  {/if}
</SectionPage>

{#if sheet === 'pairing'}
  <PairingSheet people={everyone} initial={me} onclose={() => { sheet = null; }} />
{:else if sheet === 'key'}
  <NewKeySheet people={everyone} cameras={$catalog ?? []} initial={me} onclose={() => { sheet = null; }} />
{:else if sheet === 'person'}
  <AddPersonSheet onclose={() => { sheet = null; }} onadded={(id) => { sheet = null; navigate(`/settings/people/${id}`); }} />
{/if}

{#if revoking}
  {@const key = revoking.key}
  <ConfirmSheet name="revoke-key" title="Revoke {key.value.name}?" confirm="Revoke Key" danger busy={revoking.busy}
    onconfirm={revokeKey} oncancel={cancelRevoke}>
    <p>Anything using this key stops at once. A new key has a new secret.</p>
  </ConfirmSheet>
{/if}

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .none {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .you {
    margin-left: var(--sw-3);
    font-weight: var(--sw-weight-regular);
    color: var(--sw-text-3);
  }
</style>
