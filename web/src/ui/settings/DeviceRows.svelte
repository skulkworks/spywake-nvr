<!--
  Signed-in devices: each with its person, when it was added and when it signs out; this
  browser is marked This device; the others have Sign Out, which asks first and revokes the device at once (safe
  to repeat; gone already counts as done). The row leaves when the mirror says the device has gone.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import type { PrincipalToken, User } from '../../lib/sw/api';
  import type { Held } from '../accounts';
  import { useSession } from '../session-context';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { revoke } from './engine';
  import { actionLine, type RowLine } from './lines';
  import { useOwner, type Confirmation, type Owner } from './owner';
  import { deviceHelp } from './people';
  import SettingsRow from './SettingsRow.svelte';

  let { devices, people, showPerson = true, owner: given }: {
    devices: readonly Held<PrincipalToken>[];
    people: ReadonlyMap<string, Held<User>>;
    /** Whose device each is: left out on a person's own page. */
    showPerson?: boolean;
    /** Whose Sign Out this is: the page's own, for a viewer's Account, whose screen gives no admin's. */
    owner?: Owner;
  } = $props();

  const session = useSession();
  /** Sign Out belongs to the page these rows are on. */
  const owner = untrack(() => given) ?? useOwner();
  const { recorder, connection, people: held } = session;
  const thisDevice = $derived($recorder?.session.principal_id ?? null);
  const timeZone = $derived($recorder?.info.timezone);

  /** The open Sign Out confirmation, with its own lifetime. */
  let asking = $state.raw<{ readonly device: Held<PrincipalToken>; readonly confirmation: Confirmation; readonly busy: boolean } | null>(null);
  let lines = $state.raw<ReadonlyMap<string, RowLine>>(new Map());

  function ask(device: Held<PrincipalToken>) {
    asking?.confirmation.end();
    asking = { device, confirmation: owner.confirmation(), busy: false };
  }
  function cancel() {
    asking?.confirmation.end();
    asking = null;
  }
  /**
   * Cancel stops what isn't sent yet (its automatic repeat included); a DELETE already sent keeps its outcome with its
   * row, and its answer closes only its own confirmation.
   */
  async function signOut() {
    const open = asking;
    if (!open || !owner.canWrite() || !open.confirmation.alive) return;
    const { device, confirmation } = open;
    asking = { ...open, busy: true };
    const outcome = await revoke(confirmation.engine, (signal) => session.client.revokeDevice(device.id, signal));
    if (owner.closed) return;
    if (asking?.confirmation === confirmation) {
      confirmation.end();
      asking = null;
    }
    if (outcome.kind === 'stopped') return;
    const next = new Map(lines);
    const line = outcome.kind === 'gone' ? null : actionLine(outcome, () => 'it still signed in');
    if (line) next.set(device.id, line);
    else next.delete(device.id);
    lines = next;
  }
</script>

{#each devices as device (device.id)}
  {@const parent = device.value.parent_id ? ($held?.devices.get(device.value.parent_id)?.value.name ?? null) : null}
  {@const person = showPerson ? (people.get(device.value.user_id)?.value.name ?? null) : null}
  <SettingsRow id="device-{device.id}" title={device.value.name}
    help={deviceHelp(device.value, person, session.serverNowUs(), timeZone, parent)} line={lines.get(device.id) ?? null}>
    {#snippet control()}
      {#if device.id === thisDevice}
        <span class="pp-tag" data-this-device>This device</span>
      {:else}
        <button type="button" class="pp-btn" data-sign-out={device.id} aria-label="Sign out {device.value.name}" disabled={$connection.down}
          onclick={() => ask(device)}>Sign Out</button>
      {/if}
    {/snippet}
  </SettingsRow>
{:else}
  <p class="none" data-no-devices>No devices are signed in.</p>
{/each}

{#if asking}
  {@const device = asking.device}
  <ConfirmSheet name="sign-out" title="Sign out {device.value.name}?" confirm="Sign Out" busy={asking.busy}
    onconfirm={signOut} oncancel={cancel}>
    <p>It can’t use this server again until it signs in with a new code.</p>
  </ConfirmSheet>
{/if}

<style>
  .none {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }
</style>
