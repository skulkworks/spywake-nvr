<!--
  A spywake.me name of one's own, in Settings → Server under the automatic address: the name and how far it is, Change… and
  Give Up…, the names there were before, or, without Spywake+, the way there. The words are in `own-name.ts`.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { OwnName } from '../../lib/sw/api';
  import { describe, type Result } from '../../lib/sw/control';
  import { pageVisible } from '../page-visible';
  import { useSession } from '../session-context';
  import { formatTime } from '../timeline/timezone';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import { isForbidden } from './engine';
  import type { RowLine as Line } from './lines';
  import {
    CHOOSING_NEEDS_PLUS, full, giveUpText, isOwnHost, keptText, LEAVES_TEXT, OWN_NAME_HELP, OWN_NAME_PLUS, OWN_NAME_TITLE, ownName, ownNameEnd, ownNameShown,
    ownNameStanding, ownNameTurn,
  } from './own-name';
  import OwnNameSheet from './OwnNameSheet.svelte';
  import { plusAccess } from './plus';
  import SettingsRow from './SettingsRow.svelte';

  let { writable, online, automatic, copy, copied }: {
    writable: boolean;
    online: boolean;
    /** The automatic address, which goes on working. */
    automatic: string | null;
    copy: (value: string) => Promise<void>;
    copied: string | null;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const { recorder } = session;
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const day = (us: number) => new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeZone }).format(us / 1_000);
  const time = (us: number) => `${formatTime(us, timeZone)} on ${day(us)}`;

  /** The sheet for choosing, with the name it starts with. */
  let choosing = $state<string | null>(null);
  let givingUp = $state(false);
  let busy = $state<'choose' | 'give-up' | null>(null);
  let line = $state.raw<Line | null>(null);
  let refused = $state.raw<Line | null>(null);
  let reading: AbortController | undefined;
  const gone = new AbortController();
  onDestroy(() => {
    gone.abort();
    ownName.set(null);
  });

  const own = $derived($ownName);
  const shown = $derived(ownNameShown(own, $plusAccess));
  const standing = $derived(own ? ownNameStanding(own) : null);
  const end = $derived(own ? ownNameEnd(own, day) : null);
  const turn = $derived(own ? ownNameTurn(own, session.serverNowUs(), day, time) : null);
  const subscribed = $derived($plusAccess?.active === true);
  const can = $derived(writable && online && busy === null);
  const onItsWay = $derived(standing !== null && standing.tone !== 'good' && own?.state !== 'stopped');

  async function read() {
    if (busy || reading) return;
    const controller = new AbortController();
    reading = controller;
    const result = await session.client.ownName(controller.signal);
    if (reading === controller) reading = undefined;
    if (controller.signal.aborted) return;
    if (result.ok) ownName.set(result.value);
    else if (isForbidden(result)) void session.checkAccess();
  }

  $effect(() => {
    if (!online || !pageVisible()) return;
    void read();
    const timer = setInterval(() => { void read(); }, onItsWay ? 3_000 : 15_000);
    return () => {
      clearInterval(timer);
      reading?.abort();
      reading = undefined;
    };
  });

  /** Sends one change. A read under way is dropped, so it can't put the old state back. */
  async function send(what: NonNullable<typeof busy>, request: (version: number, signal: AbortSignal) => Promise<Result<OwnName>>,
    done: () => void, failed: (line: Line) => void) {
    if (!own || busy || !settings.canWrite()) return;
    const leaves = isOwnHost(own, location.hostname);
    busy = what;
    line = refused = null;
    reading?.abort();
    reading = undefined;
    const result = await request(own.version, gone.signal);
    if (gone.signal.aborted) return;
    busy = null;
    if (result.ok) {
      ownName.set(result.value);
      done();
      // This page's address has just stopped answering.
      if (leaves && automatic && !isOwnHost(result.value, location.hostname)) location.assign(`${automatic}settings/server`);
      return;
    }
    if (isForbidden(result)) void session.checkAccess();
    else if (result.kind === 'api' && result.status === 429) failed({ tone: 'bad', text: 'Too many attempts. Try again in an hour.' });
    else if (result.kind === 'api' && result.status === 412) failed({ tone: 'slow', text: 'The name was changed on another device a moment ago. Check it and try again.' });
    else failed({ tone: 'bad', text: describe(result) });
    void read();
  }

  function choose(name: string) {
    void send('choose', (version, signal) => session.client.putOwnName(name, version, signal),
      () => { choosing = null; }, (bad) => { refused = bad; });
  }

  function giveUp() {
    givingUp = false;
    void send('give-up', (version, signal) => session.client.giveUpOwnName(version, signal), () => {}, (bad) => { line = bad; });
  }

  function open(name: string) {
    refused = null;
    choosing = name;
  }
</script>

{#if shown === 'needs-plus'}
  <SettingsRow id="own-name" title={OWN_NAME_TITLE} help={OWN_NAME_PLUS} href="/settings/plus" />
{:else if shown === 'names' && own && turn}
  {#if own.name !== undefined && standing}
    {@const url = own.url}
    <SettingsRow id="own-name" title={OWN_NAME_TITLE} line={end ? { tone: 'slow', text: end } : null}>
      {#snippet detail()}
        <span class="address" data-own-name>{url ?? full(own.name ?? '')}</span>
        {#if standing.help}<span class="help">{standing.help}</span>{/if}
      {/snippet}
      {#snippet control()}
        <span class="state {standing.tone}" data-own-state={own.state} aria-live="polite">{standing.label}</span>
        {#if url}
          <button type="button" class="nf-btn nf-small" aria-label="Copy your own address" onclick={() => copy(url)}>{copied === url ? 'Copied' : 'Copy'}</button>
        {:else if own.state === 'stopped'}
          <a class="nf-link" href="/settings/plus">Spywake+</a>
        {/if}
      {/snippet}
    </SettingsRow>
    <SettingsRow id="own-name-change" title="Change the name" help={subscribed ? turn.help : 'Changing it needs Spywake+ on this server.'} {line}>
      {#snippet control()}
        <button type="button" class="nf-btn nf-small" disabled={!can || !subscribed || !turn.now} onclick={() => open('')}>Change…</button>
        <button type="button" class="nf-btn nf-small" disabled={!can} aria-busy={busy === 'give-up'} onclick={() => { givingUp = true; }}>{busy === 'give-up' ? 'Giving up…' : 'Give Up…'}</button>
      {/snippet}
    </SettingsRow>
  {:else}
    <SettingsRow id="own-name" title={OWN_NAME_TITLE} help={!subscribed ? CHOOSING_NEEDS_PLUS : turn.now ? OWN_NAME_HELP : turn.help} {line}>
      {#snippet control()}
        {#if !subscribed}<a class="nf-link" href="/settings/plus">Spywake+</a>{/if}
        <button type="button" class="nf-btn nf-small" disabled={!can || !subscribed || !turn.now} onclick={() => open('')}>Choose…</button>
      {/snippet}
    </SettingsRow>
  {/if}
  {#each own.kept as former (former.name)}
    <SettingsRow id="own-name-kept" title={full(former.name)} help={keptText(day(former.until_us))} dim>
      {#snippet control()}
        <button type="button" class="nf-btn nf-small" aria-label="Take back {full(former.name)}…" disabled={!can || !subscribed || !turn.now}
          onclick={() => open(former.name)}>Take Back…</button>
      {/snippet}
    </SettingsRow>
  {/each}
{/if}

{#if choosing !== null && own}
  <OwnNameSheet {own} start={choosing} sending={busy === 'choose'} {refused} leaves={isOwnHost(own, location.hostname)} onchoose={choose}
    onedit={() => { refused = null; }} onclose={() => { if (busy !== 'choose') choosing = null; }} />
{/if}

{#if givingUp && own?.name !== undefined}
  <ConfirmSheet name="give-up-name" title="Give up {full(own.name)}?" confirm="Give Up" onconfirm={giveUp} oncancel={() => { givingUp = false; }}>
    <p>{giveUpText(own, day)}</p>
    {#if turn && !turn.now && own.change_from_us !== undefined}<p>You can choose another name from {day(own.change_from_us)}.</p>{/if}
    {#if isOwnHost(own, location.hostname)}<p>{LEAVES_TEXT}</p>{/if}
  </ConfirmSheet>
{/if}

<style>
  .address {
    overflow-wrap: anywhere;
  }

  .help {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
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
