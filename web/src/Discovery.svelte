<!--
  Add cameras (Settings → Cameras → Add Cameras…, and the diagnostics page): an ONVIF scan of the server's network,
  then one row per device found, in address order, with its address and make and model on the left and, on the right,
  Add, or "Added as" the camera it already is.

  What a row can say, by decision: an ONVIF scan gives the model (its hardware scope) and no maker,
  so a row shows the model alone unless another method gave a make; that is enough to tell the models apart, with the
  address beside it. The server matches a configured camera by the add's key, else by literal IP addresses only: a
  camera configured by host name (rtsp://porch.example/main) is not found by its address, but once added through this
  sheet it matches by key.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import { addedText, deviceName, foundSummary, rowState, sortCandidates } from './discovery-rows';
  import type { AddedCamera, EnteredLogin, Item_for_Discovery } from './lib/sw/api';
  import { describe } from './lib/sw/control';
  import type { Control } from './lib/sw/control';
  import { EXPIRED_MESSAGE, search, startHold, type Gate } from './discovery-search';

  let { client, gate, cameraHref, onopen }: {
    client: Control;
    /** When the job may be read (see `Gate`). */
    gate?: Gate;
    /** Where an added camera's name links to; without it the name is plain text. */
    cameraHref?: (id: string) => string;
    /** Called when that link is followed. */
    onopen?: () => void;
  } = $props();
  let job = $state<Item_for_Discovery>();
  let outcomes = $state<Record<string, AddedCamera>>({});
  let searching = $state(false);
  /** The candidate whose add is running. */
  let adding = $state<string | null>(null);
  const busy = $derived(searching || adding !== null);
  /**
   * A login entered on a row: the candidate whose form is open, what is typed in it, and a
   * line under it. The login goes with the add itself, and the server keeps it only once the camera accepts it. The
   * password lives only in the form: it is cleared when the add answers, when the form closes and when the sheet goes,
   * and is never put in a message or a line.
   */
  let loginFor = $state<string | null>(null);
  let loginUser = $state('');
  let loginPassword = $state('');
  let loginLine = $state('');
  /** The password field, which takes the focus back when the password is to be typed again. */
  let passwordField = $state<HTMLInputElement>();
  /** The candidates whose last add carried a login entered on the row: its answer is about that login. */
  let triedEntered = $state<Record<string, boolean>>({});
  /**
   * Each row's port still to approve, with the user name of the login entered for the add that asked for it (null when
   * that add used the saved logins). It lasts until an add for the row is answered or the sheet closes, so a request
   * that fails keeps it, and an approval that needs the login always goes with it.
   */
  let pending = $state<Record<string, { port: number; user: string | null }>>({});
  let message = $state('');
  let disposed = false;
  /**
   * Until when a throttled start asked to wait, and the clock that counts it down. The deadline is
   * kept outside the sheet (`startHold`), so a wait still running when the sheet opens goes on.
   */
  let waitUntil = $state(startHold.until());
  let now = $state(Date.now());
  let ticking: ReturnType<typeof setInterval> | undefined;
  const waitLeft = $derived(Math.max(0, Math.ceil((waitUntil - now) / 1000)));
  if (startHold.until() > Date.now()) tick();

  const rows = $derived(job ? sortCandidates(job.value.candidates).map((candidate) => ({
    candidate,
    state: rowState(candidate, outcomes[candidate.id], triedEntered[candidate.id] === true,
      pending[candidate.id] && { port: pending[candidate.id].port, login: pending[candidate.id].user !== null }),
  })) : []);
  const addedCount = $derived(rows.filter(({ state }) => state.kind === 'added').length);

  onDestroy(() => {
    disposed = true;
    loginPassword = '';
    clearInterval(ticking);
  });

  /** Keep the button unavailable until the server's wait is over, counting it down. */
  function holdFor(seconds: number) {
    now = Date.now();
    waitUntil = now + seconds * 1000;
    startHold.hold(waitUntil);
    tick();
  }

  function tick() {
    clearInterval(ticking);
    ticking = setInterval(() => {
      now = Date.now();
      if (now >= waitUntil) clearInterval(ticking);
    }, 250);
  }

  async function discover() {
    searching = true;
    message = '';
    job = undefined;
    outcomes = {};
    triedEntered = {};
    pending = {};
    closeLogin();
    try {
      const end = await search({ client, gate, stopped: () => disposed, onjob: (found) => { job = found; } });
      if (end.kind === 'held') holdFor(end.seconds);
      else if (end.kind === 'error') message = end.message;
      else if (end.kind === 'expired') message = EXPIRED_MESSAGE;
      else if (end.kind === 'finished' && end.job.value.state === 'failed') message = 'The search for cameras failed. Try again.';
    } finally { searching = false; }
  }

  async function add(candidate: string, port?: number) {
    if (!job || busy) return;
    adding = candidate;
    try {
      await send(candidate, port);
    } finally { adding = null; }
  }

  /**
   * The add itself, with a login entered on the row when there is one. The row's answer comes only from this request:
   * the last one is gone before it is sent, so a request that fails leaves no earlier answer to be read as its own.
   */
  async function send(candidate: string, port?: number, login?: EnteredLogin) {
    if (!job) return;
    const id = job.id;
    message = '';
    delete outcomes[candidate];
    triedEntered[candidate] = login !== undefined;
    const result = await client.addCandidates(id, {
      candidates: [candidate],
      ...(login === undefined ? {} : { login }),
      ...(port === undefined ? {} : { rtsp_ports: [{ candidate_id: candidate, port }] }),
    });
    if (disposed) return;
    if (!result.ok) { message = `The request to add this camera failed. ${describe(result)}`; return; }
    const outcome = result.value.find(({ candidate_id }) => candidate_id === candidate);
    if (!outcome) { message = 'The server returned no result for this camera.'; return; }
    // The answer names the camera: nothing more is read, and the next Add is ready now.
    outcomes[candidate] = outcome;
    if (!outcome.camera_id && outcome.rtsp_port != null) pending[candidate] = { port: outcome.rtsp_port, user: login?.username ?? null };
    else delete pending[candidate];
  }

  /** The field to type in first takes the focus when the form opens. */
  function focusWhen(node: HTMLInputElement, first: boolean) {
    if (first) node.focus();
  }

  /** Open the row's login form, empty or with the user name of the login an approval needs. */
  function openLogin(candidate: string, user = '') {
    loginFor = candidate;
    loginUser = user;
    loginPassword = '';
    loginLine = '';
  }

  function closeLogin() {
    loginFor = null;
    loginPassword = '';
    loginLine = '';
  }

  /**
   * Add the camera with the login typed on the row: it goes with the add, which tries it alone,
   * and the server saves it among its logins only once the camera accepts it. A camera that streams on a port to
   * approve asks for the password again with the approval, which repeats the add with the login.
   */
  async function addWithLogin(event: SubmitEvent, candidate: string, port: number | null) {
    event.preventDefault();
    if (!job || busy) return;
    const username = loginUser.trim();
    if (!username || !loginPassword) {
      loginLine = !username ? 'Enter the camera’s user name.' : 'Enter the camera’s password.';
      return;
    }
    adding = candidate;
    loginLine = '';
    try {
      await send(candidate, port ?? undefined, { username, password: loginPassword });
    } finally {
      adding = null;
      loginPassword = '';
    }
    if (disposed || loginFor !== candidate) return;
    const outcome = outcomes[candidate];
    if (outcome?.camera_id) { closeLogin(); return; }
    if (outcome?.rtsp_port != null) {
      loginLine = `Enter the password again to approve port ${outcome.rtsp_port} and add the camera with this login.`;
    }
    // The user name stays for another try; the password is typed again.
    passwordField?.focus();
  }
</script>

<h2>Add cameras</h2>
<div class="find">
  <button type="button" class="find-button" onclick={discover} disabled={busy || waitLeft > 0} aria-busy={searching} data-discovery-find>
    {#if searching}<span class="spinner" aria-hidden="true"></span>Looking for cameras…{:else}Find ONVIF cameras{/if}
  </button>
  {#if searching}<p class="note" role="status" data-discovery-searching>This takes a few seconds.</p>{/if}
  {#if waitLeft > 0 && !searching}<p class="note" role="status" data-discovery-wait>The server is busy. Try again in {waitLeft} s.</p>{/if}
</div>
{#if message}<p class="message" role="alert">{message}</p>{/if}
{#if job?.value.state === 'complete' && !searching}
  {#if !rows.length}
    <p class="empty" data-discovery-empty>No cameras found. Check that each camera is on, on this server’s network, and has ONVIF turned on, then look again.</p>
  {:else}
    <p class="summary" data-discovery-summary>{foundSummary(rows.length, addedCount)}</p>
    <ul class="rows" data-discovery-rows>
      {#each rows as { candidate, state } (candidate.id)}
        <li class="row" data-candidate={candidate.id} data-address={candidate.address} data-state={state.kind}>
          <span class="identity">
            <span class="address">{candidate.address}</span>
            <span class="device">{deviceName(candidate)}</span>
            {#each candidate.warnings as warning, i (i)}<span class="warning">{warning}</span>{/each}
            {#if state.kind === 'approve' || (state.kind === 'added' && state.port !== null)}
              <span class="note" role="status">Approval is required for RTSP port {state.port}.</span>
            {:else if (state.kind === 'add' || state.kind === 'added') && state.error}
              <span class="error" role="alert">{state.error}</span>
            {/if}
          </span>
          <span class="action">
            {#if state.kind === 'added'}
              <span class="added" data-added={state.id}>
                <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3.5 8.5l3 3 6-7" /></svg>
                {#if state.name && cameraHref}
                  <span>Added as <a href={cameraHref(state.id)} onclick={() => onopen?.()}>{state.name}</a></span>
                {:else}
                  <span>{addedText(state.name)}</span>
                {/if}
              </span>
              <!-- Only an address matched: likely this camera, but another device may answer there. -->
              {#if state.match === 'address'}
                {#if adding === candidate.id}
                  <span class="working" role="status"><span class="spinner" aria-hidden="true"></span>Adding…</span>
                {:else if state.port !== null}
                  {@const port = state.port}
                  <button type="button" class="anyway sw-link" onclick={() => add(candidate.id, port)} disabled={busy} data-add-anyway
                    aria-label="Approve port {port} and add the device at {candidate.address} as a new camera">Approve port {port} and add anyway</button>
                {:else}
                  <button type="button" class="anyway sw-link" onclick={() => add(candidate.id)} disabled={busy} data-add-anyway
                    aria-label="Add the device at {candidate.address} as a new camera">Add anyway</button>
                {/if}
              {/if}
            {:else if adding === candidate.id}
              <span class="working" role="status"><span class="spinner" aria-hidden="true"></span>Adding…</span>
            {:else if loginFor === candidate.id}
              <!-- The form below has the row's action: its Add, or its approval with the login. -->
            {:else if state.kind === 'approve' && state.login}
              <!-- The approval needs the login entered for the add that asked for it: it reopens the form, never adding without it. -->
              <button type="button" onclick={() => openLogin(candidate.id, pending[candidate.id]?.user ?? '')} disabled={busy} data-approve-login
                aria-label="Approve port {state.port} and add the camera at {candidate.address} with its login">Approve port {state.port} and add</button>
            {:else if state.kind === 'approve'}
              <button type="button" onclick={() => add(candidate.id, state.port)} disabled={busy}>Approve port {state.port} and add</button>
            {:else if state.kind === 'add' && state.login}
              <button type="button" onclick={() => openLogin(candidate.id)} disabled={busy} data-enter-login
                aria-label="Enter the login for the camera at {candidate.address}">Enter Login…</button>
            {:else}
              <button type="button" onclick={() => add(candidate.id)} disabled={busy} aria-label="Add the camera at {candidate.address}">Add</button>
            {/if}
          </span>
          {#if loginFor === candidate.id}
            {@const port = state.kind === 'approve' ? state.port : null}
            <form class="login" onsubmit={(event) => addWithLogin(event, candidate.id, port)} data-login-form>
              <div class="pair">
                <label class="field">
                  <span>User name</span>
                  <input type="text" bind:value={loginUser} autocomplete="off" spellcheck="false" use:focusWhen={!loginUser} data-login-username />
                </label>
                <label class="field">
                  <span>Password</span>
                  <input type="password" bind:value={loginPassword} bind:this={passwordField} use:focusWhen={!!loginUser} autocomplete="new-password" data-login-password />
                </label>
              </div>
              <p class="help">The server tries this login at this camera only. If the camera accepts it, the camera is added and the server keeps the login with its others.</p>
              {#if loginLine}<p class="error" role="alert" data-login-line>{loginLine}</p>{/if}
              <div class="login-buttons">
                <button type="button" onclick={closeLogin} disabled={busy} data-login-cancel>Cancel</button>
                {#if port !== null}
                  <button type="submit" disabled={busy} data-login-add aria-label="Approve port {port} and add the camera at {candidate.address} with this login">Approve port {port} and add</button>
                {:else}
                  <button type="submit" disabled={busy} data-login-add aria-label="Add the camera at {candidate.address} with this login">Add</button>
                {/if}
              </div>
            </form>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
{/if}

<style>
  .find {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-3) var(--sw-5);
  }

  .find-button {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
  }

  .find-button[aria-busy='true']:disabled {
    cursor: progress;
  }

  .note,
  .summary,
  .empty,
  .message {
    margin: 0;
    color: var(--sw-text-2);
  }

  .find .note {
    font-size: var(--sw-size-caption);
  }

  .summary,
  .empty,
  .message {
    margin-top: var(--sw-5);
  }

  .message {
    color: var(--sw-bad);
  }

  .summary {
    margin-bottom: var(--sw-3);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
    background: var(--sw-chrome);
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-card);
    overflow: hidden;
  }

  .row {
    display: flex;
    align-items: center;
    gap: var(--sw-5);
    min-height: 48px;
    padding: 8px var(--sw-5);
  }

  .row {
    flex-wrap: wrap;
  }

  .login {
    flex: 1 0 100%;
    display: flex;
    flex-direction: column;
    gap: var(--sw-3);
    padding: var(--sw-3) 0 var(--sw-2);
  }

  .login .pair {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-4);
  }

  .login .field {
    flex: 1 1 12rem;
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    min-width: 0;
    color: var(--sw-text-2);
  }

  .login input {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text);
    font: inherit;
  }

  .login input[type='text'] {
    font-family: var(--sw-mono);
  }

  .login .help,
  .login .error {
    margin: 0;
    font-size: var(--sw-size-caption);
  }

  .login .help {
    color: var(--sw-text-3);
  }

  .login-buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-3);
  }

  .row + .row {
    border-top: 1px solid var(--sw-hairline);
  }

  .identity {
    flex: 1;
    min-width: 0;
  }

  .identity > span {
    display: block;
  }

  .address {
    font-weight: var(--sw-weight-medium);
    font-variant-numeric: tabular-nums;
    overflow-wrap: anywhere;
  }

  .device,
  .warning,
  .identity .note,
  .error {
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
    overflow-wrap: anywhere;
  }

  .warning {
    color: var(--sw-slow);
  }

  .error {
    color: var(--sw-bad);
  }

  .action {
    flex: none;
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    justify-content: center;
    gap: var(--sw-1);
    max-width: 55%;
    text-align: right;
  }

  .added,
  .working {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
    color: var(--sw-text-2);
  }

  .added svg {
    flex: none;
    width: 14px;
    height: 14px;
    fill: none;
    stroke: var(--sw-live);
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .added a {
    color: var(--sw-text);
  }

  /* A quiet text button: adding anyway is the exception, so it never competes with Add. Scoped under .action so it
     wins over the Settings sheet's own button look. */
  .action .anyway {
    min-height: 0;
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-text-3);
    font: inherit;
    font-size: var(--sw-size-caption);
    text-decoration: underline;
    text-underline-offset: 2px;
    cursor: pointer;
  }

  .action .anyway:not(:disabled):is(:hover, :focus-visible) {
    color: var(--sw-text);
  }

  .spinner {
    flex: none;
    box-sizing: border-box;
    width: 14px;
    height: 14px;
    border: 2px solid var(--sw-hairline-strong);
    border-top-color: var(--sw-text);
    border-radius: 50%;
    animation: turn 0.8s linear infinite;
  }

  @keyframes turn {
    to {
      transform: rotate(1turn);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .spinner {
      animation-duration: 2.4s;
    }
  }

  @media (pointer: coarse) {
    .action .anyway {
      min-height: var(--sw-hit-touch);
    }
  }

  @media (max-width: 480px) {
    .row {
      flex-wrap: wrap;
      gap: var(--sw-2) var(--sw-5);
    }

    .action {
      max-width: none;
      margin-left: auto;
    }
  }
</style>
