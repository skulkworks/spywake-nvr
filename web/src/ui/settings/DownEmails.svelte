<!--
  The email when this server is down, on the Spywake+ page: the switch, the addresses with how each stands, and a field for
  another. Nothing is sent before the button beside the field is pressed. The words are in `down-watch.ts`.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { DownWatch, PutDownWatch } from '../../lib/sw/api';
  import { describe } from '../../lib/sw/control';
  import { itemIn } from '../mirror-items';
  import { pageVisible } from '../page-visible';
  import { useSession } from '../session-context';
  import { useSettings } from './context';
  import {
    addressStanding, ANOTHER_HELP, canSwitch, DOWN_WATCH_HELP, DOWN_WATCH_TITLE, downWatch, downWatchLine, FIRST_HELP, MOST_ADDRESSES, suggested, tooMany,
  } from './down-watch';
  import { isForbidden } from './engine';
  import type { RowLine as Line } from './lines';
  import { NEEDS_PLUS, plusAccess } from './plus';
  import RowLine from './RowLine.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';

  let { writable, online }: { writable: boolean; online: boolean } = $props();

  const session = useSession();
  const settings = useSettings();
  const { recorder, entries } = session;

  /** What is being sent: the switch, the field, or something about one address. */
  let busy = $state<'switch' | 'add' | `again ${string}` | `remove ${string}` | null>(null);
  /** Switched on here, with no address sent yet. */
  let started = $state(false);
  let typed = $state('');
  let switchLine = $state.raw<Line | null>(null);
  let fieldLine = $state.raw<Line | null>(null);
  let addressLine = $state.raw<{ readonly address: string; readonly line: Line } | null>(null);
  let reading: AbortController | undefined;
  const gone = new AbortController();
  onDestroy(() => {
    gone.abort();
    downWatch.set(null);
  });

  const watch = $derived($downWatch);
  const starting = $derived(started && watch?.enabled === false);
  const can = $derived(writable && online && busy === null);
  const own = $derived(itemIn($entries, 'user', $recorder?.session.user_id)?.value.email ?? undefined);
  const addresses = $derived(watch?.enabled ? watch.addresses : []);
  const waiting = $derived(addresses.some((address) => address.state !== 'confirmed'));

  async function read() {
    if (busy || reading) return;
    const controller = new AbortController();
    reading = controller;
    const result = await session.client.downWatch(controller.signal);
    if (reading === controller) reading = undefined;
    if (controller.signal.aborted) return;
    if (result.ok) downWatch.set(result.value);
    else if (isForbidden(result)) void session.checkAccess();
  }

  $effect(() => {
    if (!online || !pageVisible()) return;
    void read();
    const timer = setInterval(() => { void read(); }, waiting ? 10_000 : 30_000);
    return () => {
      clearInterval(timer);
      reading?.abort();
      reading = undefined;
    };
  });

  /** Sends one change. A read under way is dropped, so it can't put the old state back. */
  async function send(what: NonNullable<typeof busy>, change: PutDownWatch, failed: (line: Line) => void, done: () => void = () => {}) {
    if (!watch || busy || !settings.canWrite()) return;
    busy = what;
    switchLine = fieldLine = addressLine = null;
    reading?.abort();
    reading = undefined;
    const result = await session.client.putDownWatch(change, watch.version, gone.signal);
    if (gone.signal.aborted) return;
    busy = null;
    if (result.ok) {
      downWatch.set(result.value);
      done();
      return;
    }
    if (isForbidden(result)) void session.checkAccess();
    else if (result.kind === 'api' && result.status === 429) failed({ tone: 'bad', text: tooMany(result.retryAfter) });
    else if (result.kind === 'api' && result.status === 412) failed({ tone: 'slow', text: 'This was changed on another device a moment ago. Check it and try again.' });
    else failed({ tone: 'bad', text: describe(result) });
    void read();
  }

  const all = (known: DownWatch) => (known.enabled ? known.addresses.map(({ address }) => address) : []);

  function flip(event: Event & { currentTarget: HTMLInputElement }) {
    const on = event.currentTarget.checked;
    // The switch shows what is so: on only once there is an address to send to, or a field for one.
    event.currentTarget.checked = starting || watch?.enabled === true;
    if (!watch) return;
    if (watch.enabled) void send('switch', { enabled: false, addresses: [] }, (line) => { switchLine = line; });
    else {
      started = on;
      event.currentTarget.checked = on;
      typed = on ? suggested(watch, own) : '';
      fieldLine = null;
    }
  }

  function add(event: SubmitEvent) {
    event.preventDefault();
    const address = typed.trim();
    if (!watch || !address) return;
    void send('add', { enabled: true, addresses: [...all(watch), address] }, (line) => { fieldLine = line; }, () => {
      typed = '';
      started = false;
    });
  }

  function again(address: string) {
    if (watch) void send(`again ${address}`, { enabled: true, addresses: all(watch), again: address }, (line) => { addressLine = { address, line }; });
  }

  function remove(address: string) {
    if (watch) void send(`remove ${address}`, { enabled: true, addresses: all(watch).filter((other) => other !== address) }, (line) => { addressLine = { address, line }; });
  }
</script>

{#if watch?.offered}
  {@const possible = canSwitch(watch, $plusAccess)}
  <SettingsGroup title="When it is down" name="down-watch">
    <SettingsRow id="down-watch" title={DOWN_WATCH_TITLE} help={possible ? DOWN_WATCH_HELP : NEEDS_PLUS}
      line={switchLine ?? (starting ? null : downWatchLine(watch, $plusAccess))}>
      {#snippet control()}
        <label class="nf-switch-hit">
          <input type="checkbox" role="switch" class="nf-switch" aria-label={DOWN_WATCH_TITLE} checked={watch.enabled || starting}
            disabled={!can || !possible} aria-busy={busy === 'switch'} onchange={flip} />
        </label>
      {/snippet}
    </SettingsRow>
    {#each addresses as known (known.address)}
      {@const { address } = known}
      {@const standing = addressStanding(known)}
      <SettingsRow title={address} help={standing.help ?? undefined} line={addressLine?.address === address ? addressLine.line : null}>
        {#snippet control()}
          {#if standing.tone}<span class="state {standing.tone}" data-down-state={known.state} aria-live="polite">{standing.label}</span>{/if}
          {#if standing.again}
            <button type="button" class="nf-btn nf-small" aria-label="Send the link to {address} again" disabled={!can || !$plusAccess?.active} aria-busy={busy === `again ${address}`}
              onclick={() => again(address)}>{busy === `again ${address}` ? 'Sending…' : 'Send Again'}</button>
          {/if}
          {#if addresses.length > 1}
            <button type="button" class="nf-btn nf-small" aria-label="Remove {address}" disabled={!can || !$plusAccess?.active} aria-busy={busy === `remove ${address}`}
              onclick={() => remove(address)}>{busy === `remove ${address}` ? 'Removing…' : 'Remove'}</button>
          {/if}
        {/snippet}
      </SettingsRow>
    {/each}
    {#if (watch.enabled || starting) && addresses.length < MOST_ADDRESSES && $plusAccess?.active}
      <SettingsRow title={starting ? 'Address' : 'Another address'} stack>
        {#snippet detail()}
          <span class="help">{starting ? FIRST_HELP : ANOTHER_HELP}</span>
          {#if fieldLine}<RowLine line={fieldLine} />{/if}
        {/snippet}
        {#snippet control()}
          <form class="enter" onsubmit={add}>
            <input class="nf-field" type="email" name="down-watch-address" aria-label="Email address" maxlength="254" autocomplete="off" autocapitalize="none" spellcheck={false}
              bind:value={typed} disabled={busy !== null} oninput={() => { fieldLine = null; }} />
            <button type="submit" class="nf-btn nf-small" disabled={!can || !typed.trim()} aria-busy={busy === 'add'}>{busy === 'add' ? 'Sending…' : 'Send Link'}</button>
          </form>
        {/snippet}
      </SettingsRow>
    {/if}
  </SettingsGroup>
{/if}

<style>
  .help {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .enter {
    display: flex;
    align-items: center;
    gap: var(--sw-2);
  }

  .enter input {
    width: 17em;
    min-width: 0;
    flex: 1 1 auto;
  }

  .state {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .state::before {
    content: "";
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--sw-live);
  }

  .state.slow { color: var(--sw-slow); }
  .state.slow::before { background: var(--sw-slow); }
  .state.bad { color: var(--sw-bad); }
  .state.bad::before { background: var(--sw-bad); }
</style>
