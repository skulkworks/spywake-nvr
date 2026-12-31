<!--
  Watching from away in the apps, the first rows of Settings → Server → Remote access: the switch, and while it is on
  its status, the devices, a test and the reset. Nothing is shown until the server offers it, which it does once we run
  a relay it could use (`away.ts`).
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { PeerAccess } from '../../lib/sw/api';
  import { describe, type Result } from '../../lib/sw/control';
  import { pageVisible } from '../page-visible';
  import { useSession } from '../session-context';
  import { AWAY_CAPABILITY, AWAY_HELP, AWAY_RESET_HELP, AWAY_TITLE, awayDevices, awayOffered, awayStatus, awayTestLine } from './away';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import { isForbidden } from './engine';
  import type { RowLine } from './lines';
  import { NEEDS_PLUS, needsPlus, plusAccess } from './plus';
  import SettingsRow from './SettingsRow.svelte';

  let { writable, online }: { writable: boolean; online: boolean } = $props();

  const session = useSession();
  const { recorder } = session;
  const settings = useSettings();
  const known = $derived($recorder?.info.capabilities.includes(AWAY_CAPABILITY) ?? false);

  let access = $state.raw<PeerAccess | null>(null);
  let busy = $state<'switch' | 'test' | 'reset' | null>(null);
  let asking = $state(false);
  let line = $state.raw<RowLine | null>(null);
  let tested = $state.raw<RowLine | null>(null);
  let resetLine = $state.raw<RowLine | null>(null);
  let reading: AbortController | undefined;
  const gone = new AbortController();
  onDestroy(() => gone.abort());

  const status = $derived(access ? awayStatus(access) : null);

  function show(value: PeerAccess) {
    // What a test found is over once things stand differently.
    if (access && (access.state !== value.state || access.problem !== value.problem)) tested = null;
    access = value;
    awayOffered.set(value.offered);
    if (value.problem === 'needs_plus' && !needsPlus($plusAccess)) void readPlus();
  }

  /** The server has just learned that this needs Spywake+: the help and the section follow. */
  async function readPlus() {
    const result = await session.client.plus(gone.signal);
    if (result.ok && !gone.signal.aborted) plusAccess.set(result.value);
  }

  async function read() {
    if (busy === 'switch' || busy === 'reset' || reading) return;
    const controller = new AbortController();
    reading = controller;
    const result = await session.client.peerAccess(controller.signal);
    if (reading === controller) reading = undefined;
    if (controller.signal.aborted) return;
    if (result.ok) show(result.value);
    else if (isForbidden(result)) void session.checkAccess();
  }

  $effect(() => {
    if (!known || !online || !pageVisible()) return;
    void read();
    const timer = setInterval(() => { void read(); }, 3_000);
    return () => {
      clearInterval(timer);
      reading?.abort();
      reading = undefined;
    };
  });

  /** Sends one change at a time. A read under way is dropped, so it can't put the old state back. */
  async function send<T>(what: 'switch' | 'test' | 'reset', request: (version: number, signal: AbortSignal) => Promise<Result<T>>,
    done: (value: T) => void, failed: (line: RowLine) => void) {
    if (!access || busy || !writable || !settings.canWrite()) return;
    busy = what;
    reading?.abort();
    reading = undefined;
    const result = await request(access.version, gone.signal);
    if (gone.signal.aborted) return;
    busy = null;
    if (result.ok) done(result.value);
    else if (isForbidden(result)) void session.checkAccess();
    else if (result.kind === 'api' && result.status === 429) {
      const minutes = Math.max(1, Math.ceil((result.retryAfter ?? 60) / 60));
      failed({ tone: 'bad', text: `Too many attempts. Try again in ${minutes} ${minutes === 1 ? 'minute' : 'minutes'}.` });
    } else failed({ tone: 'bad', text: describe(result) });
    void read();
  }

  function change(event: Event & { currentTarget: HTMLInputElement }) {
    if (!access) return;
    const enabled = event.currentTarget.checked;
    // It shows what the server says, once it has.
    event.currentTarget.checked = access.enabled;
    line = tested = resetLine = null;
    void send('switch', (version, signal) => session.client.putPeerAccess(enabled, version, signal), show, (bad) => { line = bad; });
  }

  function test() {
    tested = null;
    void send('test', (_, signal) => session.client.testPeerAccess(signal), ({ result }) => { tested = awayTestLine(result); }, (bad) => { tested = bad; });
  }

  function reset() {
    asking = false;
    resetLine = tested = null;
    void send('reset', (version, signal) => session.client.resetPeerAccess(version, signal), (value) => {
      show(value);
      resetLine = { tone: 'info', text: 'Done. Open Spywake at home once on every device.' };
    }, (bad) => { resetLine = bad; });
  }
</script>

{#snippet said(good: RowLine | null)}
  {#if good?.tone === 'info'}<span class="said" role="status">{good.text}</span>{/if}
{/snippet}

{#if access?.offered}
  <SettingsRow id="watch-away" title={AWAY_TITLE} help={needsPlus($plusAccess) ? NEEDS_PLUS : AWAY_HELP} {line}>
    {#snippet control()}
      <input type="checkbox" role="switch" class="nf-switch" aria-label={AWAY_TITLE}
        checked={access?.enabled ?? false} disabled={!writable || busy !== null} onchange={change} />
    {/snippet}
  </SettingsRow>
  {#if status && (access.enabled || access.problem)}
    <SettingsRow id="watch-away-status" title="Status" help={status.help ?? undefined} line={tested?.tone === 'bad' ? tested : null}>
      {#snippet detail()}{@render said(tested)}{/snippet}
      {#snippet control()}
        <span class="state {status.tone}" data-away-state={access?.state} aria-live="polite">{status.label}</span>
        {#if access?.enabled}
          <button type="button" class="nf-btn nf-small" aria-label="Test watching from away" disabled={!writable || busy !== null}
            aria-busy={busy === 'test'} onclick={test}>{busy === 'test' ? 'Testing…' : 'Test'}</button>
        {/if}
      {/snippet}
    </SettingsRow>
  {/if}
  {#if access.enabled}
    <SettingsRow id="watch-away-devices" title="Devices" help={awayDevices(access.devices)} />
    <SettingsRow id="watch-away-reset" title="Reset watching from away" help={AWAY_RESET_HELP} line={resetLine?.tone === 'bad' ? resetLine : null}>
      {#snippet detail()}{@render said(resetLine)}{/snippet}
      {#snippet control()}
        <button type="button" class="nf-btn nf-small" disabled={!writable || busy !== null} onclick={() => { asking = true; }}>Reset…</button>
      {/snippet}
    </SettingsRow>
  {/if}
{/if}

{#if asking}
  <ConfirmSheet name="reset-away" title="Reset watching from away?" confirm="Reset" onconfirm={reset} oncancel={() => { asking = false; }}>
    <p>{AWAY_RESET_HELP}</p>
    <p>Anyone watching from away now is cut off. Do this if somebody may have got hold of this server’s files.</p>
  </ConfirmSheet>
{/if}

<style>
  .said {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text);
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
    background: var(--sw-text-3);
  }

  .state.good::before { background: var(--sw-live); }
  .state.slow { color: var(--sw-slow); }
  .state.slow::before { background: var(--sw-slow); }
  .state.bad { color: var(--sw-bad); }
  .state.bad::before { background: var(--sw-bad); }
  .state.quiet::before { display: none; }
</style>
