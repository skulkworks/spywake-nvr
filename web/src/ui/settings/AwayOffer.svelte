<!--
  Watching from away, offered once beside the code for a new device: one
  sentence and Turn On, under everything the sheet is for. It shows only when the server offers it and it is off, and
  this browser never shows it for this server again.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { PeerAccess } from '../../lib/sw/api';
  import { describe } from '../../lib/sw/control';
  import { useSession } from '../session-context';
  import { AWAY_CAPABILITY, takeAwayOffer } from './away';
  import { useSettings } from './context';
  import { isForbidden } from './engine';
  import { needsPlus, PLUS_CAPABILITY, plusAccess } from './plus';

  const session = useSession();
  const settings = useSettings();
  const { recorder, connection } = session;

  let access = $state.raw<PeerAccess | null>(null);
  let busy = $state(false);
  let failed = $state('');
  const gone = new AbortController();
  onDestroy(() => gone.abort());

  async function look() {
    const info = $recorder?.info;
    if (!info?.capabilities.includes(AWAY_CAPABILITY)) return;
    const result = await session.client.peerAccess(gone.signal);
    let plus = $plusAccess;
    if (!plus && info.capabilities.includes(PLUS_CAPABILITY)) {
      const answer = await session.client.plus(gone.signal);
      if (!answer.ok) return;
      plus = answer.value;
    }
    // Not an offer while the server would need something else first.
    if (needsPlus(plus)) return;
    if (gone.signal.aborted || !result.ok || !result.value.offered || result.value.enabled) return;
    if (takeAwayOffer(() => localStorage, info.id)) access = result.value;
  }
  void look();

  async function turnOn() {
    if (!access || busy || !settings.canWrite()) return;
    busy = true;
    failed = '';
    const result = await session.client.putPeerAccess(true, access.version, gone.signal);
    if (gone.signal.aborted) return;
    busy = false;
    if (result.ok) access = result.value;
    else if (isForbidden(result)) void session.checkAccess();
    else failed = describe(result);
  }
</script>

{#if access}
  <div class="offer" data-away-offer>
    <p class="pp-text" role="status">
      {#if access.enabled}
        Watching from away is on. The new device can use it once it has signed in at home.
      {:else}
        The apps can also reach this server from away, with no port opened on your router. You can change this later in Settings → Server.
      {/if}
    </p>
    {#if !access.enabled}
      <button type="button" class="pp-btn" disabled={busy || $connection.down} aria-busy={busy} onclick={turnOn}>Turn On</button>
    {/if}
    {#if failed}<p class="pp-text bad" role="alert">{failed}</p>{/if}
  </div>
{/if}

<style>
  .offer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-4);
    margin-top: var(--sw-6);
    padding-top: var(--sw-5);
    border-top: 1px solid var(--sw-hairline);
  }

  .offer .pp-text {
    flex: 1 1 220px;
    margin: 0;
  }

  .bad {
    color: var(--sw-bad-text);
  }
</style>
