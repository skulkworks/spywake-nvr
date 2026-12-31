<script lang="ts">
  import Cameras from './Cameras.svelte';
  import type { Session } from './lib/sw/api';
  import { Control, describe } from './lib/sw/control';
  import { resetPageMedia } from './lib/sw/media-proxy';

  const client = location.protocol === 'https:' ? new Control() : null;
  let session = $state<Session | null>(null);
  let busy = $state(true);
  let message = $state('');
  let code = $state('');
  let name = $state('Browser');

  async function readSession() {
    if (!client) return;
    const result = await client.session();
    session = result.ok ? result.value : null;
    message = !result.ok && !(result.kind === 'api' && result.status === 401) ? describe(result) : '';
  }

  $effect(() => { void readSession().finally(() => { busy = false; }); });

  function expired() {
    session = null;
    message = 'Your session has ended.';
  }

  $effect(() => { if (!session) resetPageMedia(); });
  $effect(() => {
    window.addEventListener('sw-media-signed-out', expired);
    return () => window.removeEventListener('sw-media-signed-out', expired);
  });

  async function signIn(event: SubmitEvent) {
    event.preventDefault();
    if (!client || busy) return;
    busy = true;
    try {
      const result = await client.redeem({ code: code.trim(), name: name.trim() });
      code = '';
      if (result.ok) await readSession();
      else message = describe(result);
    } finally {
      busy = false;
    }
  }

  async function signOut() {
    if (!client || busy) return;
    busy = true;
    try {
      const result = await client.logout();
      if (result.ok || (result.kind === 'api' && result.status === 401)) session = null;
      else message = describe(result);
    } finally {
      busy = false;
    }
  }
</script>

<main>
  <h1>Spywake diagnostics</h1>
  {#if !client}
    <p>Open the server’s HTTPS address from the installer.</p>
  {:else if session}
    <button onclick={signOut} disabled={busy}>Sign out</button>
    <Cameras {client} admin={session.role === 'admin'} signedOut={expired} />
  {:else}
    <h2>Sign in</h2>
    <p>For a self-signed certificate, compare its fingerprint in the browser certificate viewer with the installer’s fingerprint before entering an invitation.</p>
    <form onsubmit={signIn}>
      <label>Invitation <input type="password" bind:value={code} required autocomplete="off" /></label>
      <label>Device name <input bind:value={name} required /></label>
      <button disabled={busy}>Sign in</button>
    </form>
  {/if}
  {#if message}<p role="alert">{message}</p>{/if}
</main>

<style>
  main { font: 1rem/1.5 system-ui, sans-serif; margin: 1rem; }
  input, button { font: inherit; }
</style>
