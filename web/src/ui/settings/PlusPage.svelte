<!--
  Settings → Spywake+, at /settings/plus: a field for the key and where to
  get one, or how the key stands, with Remove… and, when another server uses it, Move Here…. It is there only once the
  server says that keys can be entered. The words are in `plus.ts`.
-->
<script lang="ts">
  import './notifications.css';
  import { onDestroy } from 'svelte';
  import type { PlusAccess } from '../../lib/sw/api';
  import { describe, type Result } from '../../lib/sw/control';
  import { CLIP_LINKS_CAPABILITY, PLUS_LINKS_HELP, PLUS_LINKS_TITLE } from '../clip-links';
  import { pageVisible } from '../page-visible';
  import { useSession } from '../session-context';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import DownEmails from './DownEmails.svelte';
  import { DOWN_WATCH_CAPABILITY, downWatch, KEY_GOES_TEXT } from './down-watch';
  import { isForbidden } from './engine';
  import type { RowLine as Line } from './lines';
  import {
    afterKey, comesText, full, goesText, isOwnHost, LEAVES_TEXT, OWN_NAME_CAPABILITY, OWN_NAME_HELP, OWN_NAME_TITLE, ownName, ownNameEnd, ownNameShown, ownNameStanding,
  } from './own-name';
  import type { SectionPageProps } from './pages';
  import { keyEnding, MOVE_TEXT, PLUS_SITE, plusAccess, plusStanding, REMOVE_TEXT } from './plus';
  import RowLine from './RowLine.svelte';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';

  let { section }: SectionPageProps = $props();

  const session = useSession();
  const settings = useSettings();
  const { recorder, connection, access } = session;
  const online = $derived(!$connection.down);
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const day = (us: number) => new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeZone }).format(us / 1_000);

  let key = $state('');
  /** Moving is of the key this server has (`held`) or of the one typed here. */
  type Move = 'move-held' | 'move-typed';
  let busy = $state<'enter' | Move | 'remove' | null>(null);
  let asking = $state<Move | 'remove' | null>(null);
  /** The key typed here is in use on another server, and can be moved from it. */
  let elsewhere = $state(false);
  let fieldLine = $state.raw<Line | null>(null);
  let keyLine = $state.raw<Line | null>(null);
  let reading: AbortController | undefined;
  const gone = new AbortController();
  onDestroy(() => {
    gone.abort();
    ownName.set(null);
  });

  const standing = $derived($plusAccess ? plusStanding($plusAccess, day) : null);
  const writable = $derived(online && $access === 'current' && $plusAccess !== null && busy === null);

  async function read() {
    if (busy || reading) return;
    const controller = new AbortController();
    reading = controller;
    const result = await session.client.plus(controller.signal);
    if (reading === controller) reading = undefined;
    if (controller.signal.aborted) return;
    if (result.ok) plusAccess.set(result.value);
    else if (isForbidden(result)) void session.checkAccess();
  }

  /** The automatic address, for a page that is open at the chosen name: that one stops with the key. */
  let automatic: string | null = null;
  /** The name that belongs to the subscription, which goes where the key goes. */
  const names = $derived($recorder?.info.capabilities.includes(OWN_NAME_CAPABILITY) ?? false);
  $effect(() => {
    if (!online || !names || !$plusAccess) return;
    const looking = new AbortController();
    void session.client.ownName(looking.signal).then(async (result) => {
      if (!result.ok || looking.signal.aborted) return;
      ownName.set(result.value);
      if (!isOwnHost(result.value, location.hostname) || automatic) return;
      const remote = await session.client.remoteAccess(looking.signal);
      if (remote.ok) automatic = remote.value.outside?.url ?? remote.value.url ?? null;
    });
    return () => looking.abort();
  });
  const nameHelp = $derived($ownName?.name === undefined ? OWN_NAME_HELP
    : ownNameEnd($ownName, day) ?? ownNameStanding($ownName)?.help ?? 'Working. It belongs to your subscription.');

  $effect(() => {
    if (!online || !pageVisible()) return;
    void read();
    const timer = setInterval(() => { void read(); }, 10_000);
    return () => {
      clearInterval(timer);
      reading?.abort();
      reading = undefined;
    };
  });

  /** Sends one change at a time. A read under way is dropped, so it can't put the old state back. */
  async function send(what: NonNullable<typeof busy>, request: (version: number, signal: AbortSignal) => Promise<Result<PlusAccess>>,
    failed: (line: Line) => void) {
    if (!$plusAccess || busy || !settings.canWrite()) return;
    const { key_ending: held } = $plusAccess;
    const own = $ownName;
    busy = what;
    fieldLine = keyLine = null;
    reading?.abort();
    reading = undefined;
    const result = await request($plusAccess.version, gone.signal);
    if (gone.signal.aborted) return;
    busy = null;
    if (what !== 'move-held') elsewhere = !result.ok && result.kind === 'api' && result.error.code === 'plus_in_use';
    if (result.ok) {
      plusAccess.set(result.value);
      key = '';
      elsewhere = false;
      const next = afterKey(own, location.hostname, automatic, held, result.value.key_ending);
      if (next) location.assign(next);
    } else if (isForbidden(result)) void session.checkAccess();
    else if (result.kind === 'api' && result.status === 429) {
      const minutes = Math.max(1, Math.ceil((result.retryAfter ?? 60) / 60));
      failed({ tone: 'bad', text: `Too many attempts. Try again in ${minutes} ${minutes === 1 ? 'minute' : 'minutes'}.` });
    } else failed({ tone: 'bad', text: describe(result) });
    if (!result.ok) void read();
  }

  function enter(event: SubmitEvent) {
    event.preventDefault();
    const typed = key.trim();
    if (!typed) return;
    void send('enter', (version, signal) => session.client.putPlus({ key: typed }, version, signal), (line) => { fieldLine = line; });
  }

  const ending = (which: Move) => (which === 'move-held' ? $plusAccess?.key_ending ?? '' : keyEnding(key));

  function move(which: Move) {
    asking = null;
    const change = which === 'move-typed' ? { key: key.trim(), move: true } : { move: true };
    void send(which, (version, signal) => session.client.putPlus(change, version, signal), (line) => {
      if (which === 'move-typed') fieldLine = line;
      else keyLine = line;
    });
  }

  function remove() {
    asking = null;
    void send('remove', (version, signal) => session.client.removePlus(version, signal), (line) => { keyLine = line; });
  }
</script>

{#snippet moveButton(which: Move)}
  <button type="button" class="nf-btn nf-small" aria-label="Move Here… the key ending in {ending(which)}" disabled={!writable} aria-busy={busy === which}
    onclick={() => { asking = which; }}>{busy === which ? 'Moving…' : 'Move Here…'}</button>
{/snippet}

<SectionPage {section}>
  {#if $plusAccess}
    {#if standing}
      <SettingsGroup title="This server" name="plus-key">
        <SettingsRow id="plus-status" title="Status" help={standing.help ?? undefined} line={standing.line}>
          {#snippet control()}
            <span class="state {standing.tone}" data-plus-state={$plusAccess?.problem ?? $plusAccess?.status} aria-live="polite">{standing.label}</span>
            {#if standing.canMove}{@render moveButton('move-held')}{/if}
          {/snippet}
        </SettingsRow>
        <SettingsRow id="plus-key" title="Key ending in {$plusAccess.key_ending}" line={keyLine}>
          {#snippet control()}
            <button type="button" class="nf-btn nf-small" disabled={!writable} aria-busy={busy === 'remove'}
              onclick={() => { asking = 'remove'; }}>{busy === 'remove' ? 'Removing…' : 'Remove…'}</button>
          {/snippet}
        </SettingsRow>
        {#if ownNameShown($ownName, $plusAccess) === 'names'}
          <SettingsRow id="plus-own-name" title={$ownName?.name === undefined ? OWN_NAME_TITLE : full($ownName.name)} help={nameHelp} href="/settings/server" />
        {/if}
        {#if $recorder?.info.capabilities.includes(CLIP_LINKS_CAPABILITY)}
          <SettingsRow id="plus-links" title={PLUS_LINKS_TITLE} help={PLUS_LINKS_HELP} href="/settings/links" />
        {/if}
      </SettingsGroup>
    {/if}
    {#if !standing || standing.wantsKey}
      <SettingsGroup title={standing ? 'Another key' : 'Your key'} name="plus-enter">
        <SettingsRow id={standing ? undefined : 'plus-key'} title="Key" stack>
          {#snippet detail()}
            <span class="help">From the email you got when you subscribed. You can subscribe at <a class="sw-link" href={PLUS_SITE} target="_blank" rel="noopener noreferrer">spywake.com/plus</a>.</span>
            {#if fieldLine}<RowLine line={fieldLine} />{/if}
          {/snippet}
          {#snippet control()}
            <form class="enter" onsubmit={enter}>
              <input class="nf-field" type="text" name="spywake-plus-key" aria-label="Spywake+ key" placeholder="SW-XXXX-XXXX-XXXX-XXXX" maxlength="80"
                autocomplete="off" autocapitalize="characters" spellcheck={false} bind:value={key} disabled={busy !== null}
                oninput={() => { fieldLine = null; elsewhere = false; }} />
              {#if elsewhere}{@render moveButton('move-typed')}
              {:else}<button type="submit" class="nf-btn nf-small" disabled={!writable || !key.trim()} aria-busy={busy === 'enter'}>{busy === 'enter' ? 'Checking…' : 'Add'}</button>{/if}
            </form>
          {/snippet}
        </SettingsRow>
      </SettingsGroup>
    {/if}
    {#if $recorder?.info.capabilities.includes(DOWN_WATCH_CAPABILITY)}<DownEmails {writable} {online} />{/if}
  {:else}
    <p class="help" role="status">Checking…</p>
  {/if}
</SectionPage>

{#if asking === 'remove'}
  <ConfirmSheet name="remove-plus" title="Remove this key?" confirm="Remove" onconfirm={remove} oncancel={() => { asking = null; }}>
    <p>{REMOVE_TEXT}</p>
    {#if goesText($ownName)}<p>{goesText($ownName)}</p>{/if}
    {#if $downWatch?.enabled}<p>{KEY_GOES_TEXT}</p>{/if}
    {#if isOwnHost($ownName, location.hostname)}<p>{LEAVES_TEXT}</p>{/if}
  </ConfirmSheet>
{:else if asking}
  {@const which = asking}
  <ConfirmSheet name="move-plus" title="Move the key ending in {ending(which)} to this server?" confirm="Move Here" onconfirm={() => move(which)} oncancel={() => { asking = null; }}>
    <p>{MOVE_TEXT}</p>
    {#if names}<p>{comesText}</p>{/if}
  </ConfirmSheet>
{/if}

<style>
  .help {
    display: block;
    margin-top: 2px;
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
