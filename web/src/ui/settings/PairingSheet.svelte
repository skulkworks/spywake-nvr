<!--
  Sign In a New Device: For (a person), the QR code, the code to type, and the time left
  ("works once, for 4:52 more"). Opening it asks the server for an invitation for the person chosen (`POST /pairings`,
  a secret-issuing action: 4.6); choosing another person asks for another. The QR code holds the invitation's payload as
  compact UTF-8 JSON (`qr.ts`). The code lives only in this sheet: closing it drops it, and its requests go with
  it (`owner.ts`).
  An answer that never arrived: when the server says it made the code already, it can't be shown, so Make Another; when
  it isn't known (no answer, or "try later" to the repeat), Check Again asks with the same key, after any Retry-After,
  and only Make Another uses a new one, saying the earlier code may exist. For stays in place in
  every state, so the focus stays on it when the person changes.
  While a code is being asked for, For can't start another; while it is unresolved, changing For or Make Another asks
  first ("Make another code for ‹name›?"), and only a yes starts a new one with a new key. A
  Retry-After on any answer holds Check Again, and 23 hours after the first send its receipt may be gone, so the sheet
  stops checking and offers only Make Another, after asking.
-->
<script lang="ts">
  import { onDestroy, tick } from 'svelte';
  import type { User } from '../../lib/sw/api';
  import type { Held } from '../accounts';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import AwayOffer from './AwayOffer.svelte';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { issue, type Invocation } from './engine';
  import { useOwner } from './owner';
  import {
    bareConflict, PAIRING_ANOTHER, PAIRING_ANOTHER_CONFIRM, PAIRING_EXPIRED, PAIRING_LOST, PAIRING_TOO_LATE, PAIRING_UNRESOLVED, pairingAnotherTitle,
    pairingView, RECEIPT_CHECK_MS, receiptOpen, type PairingView,
  } from './people';
  import { copyInvitation, formatCode, pairingLink, pairingText, qrMatrix, qrPath, QUIET, timeLeft } from './qr';
  import SheetOffline from './SheetOffline.svelte';
  import './people.css';

  let { people, initial, onclose }: {
    /** Everyone an invitation can be for, in the list's order. */
    people: readonly Held<User>[];
    /** Who it is for at first. */
    initial: string | null;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const owner = useOwner();
  const { connection } = session;

  // svelte-ignore state_referenced_locally
  let forId = $state(initial && people.some((person) => person.id === initial) ? initial : (people[0]?.id ?? ''));
  let view = $state.raw<PairingView>({ kind: 'issuing' });
  /** When Check Again may ask (a Retry-After), by this browser's clock in ms; null when it may now. */
  let waitUntil = $state<number | null>(null);
  /** When the current invocation was first sent, by this browser's clock: Check Again stops `RECEIPT_CHECK_MS` after it. */
  let sentAt = $state(0);
  let asking = 0;
  let copyStatus = $state('');
  /** Who a new code would be for, while the person is asked whether to make one with an earlier one maybe made. */
  let another = $state<string | null>(null);

  /** Asks about an invitation for the person chosen: a new one with a new key, or (`resume`) the unresolved one again. */
  async function ask(resume?: Invocation) {
    const mine = ++asking;
    if (!forId || owner.closed) return;
    waitUntil = null;
    copyStatus = '';
    // Its receipt may be gone: asking with the same key could make a new code.
    if (resume && !receiptOpen(sentAt, Date.now())) {
      view = { kind: 'too-late' };
      return;
    }
    if (!resume) sentAt = Date.now();
    view = { kind: 'issuing' };
    const user = forId;
    const outcome = await issue(owner.engine, (each, signal) => session.client.issuePairing({ user_id: user }, each, signal),
      { ...(resume ? { resume } : {}), unresolved: bareConflict });
    if (owner.closed || mine !== asking) return;
    const next = pairingView(outcome);
    // Asking again found it still unresolved, or the server not answering: it stays unresolved with its key.
    if (resume && (next.kind === 'failed' && (outcome.kind === 'offline' || outcome.kind === 'forbidden'))) view = { kind: 'unresolved', invocation: resume, retryAfterMs: null };
    else view = next;
    if (view.kind === 'unresolved' && view.retryAfterMs) waitUntil = Date.now() + view.retryAfterMs;
  }
  const make = () => ask();
  make();
  /** An earlier code may exist (unresolved, or past checking): a new one only after asking. */
  const mayExist = $derived(view.kind === 'unresolved' || view.kind === 'too-late');
  function makeAnother() {
    if (mayExist) another = forId;
    else make();
  }
  /**
   * For changed. While a code is being asked for it can't start another; while one is unresolved it asks first.
   * For shows who the code is for until a new one starts.
   */
  function choose(event: Event & { currentTarget: HTMLSelectElement }) {
    const wanted = event.currentTarget.value;
    event.currentTarget.value = forId;
    if (wanted === forId || view.kind === 'issuing') return;
    if (mayExist) another = wanted;
    else {
      forId = wanted;
      make();
    }
  }
  function startAnother() {
    if (another === null) return;
    forId = another;
    another = null;
    make();
  }
  // Unresolved past the receipt window: no more checking.
  $effect(() => {
    if (view.kind !== 'unresolved') return;
    const timer = setTimeout(() => {
      if (view.kind === 'unresolved') {
        asking++;
        view = { kind: 'too-late' };
        waitUntil = null;
      }
    }, Math.max(0, sentAt + RECEIPT_CHECK_MS - Date.now()));
    return () => clearTimeout(timer);
  });
  onDestroy(() => {
    view = { kind: 'issuing' };
  });

  // The time left, by the server's clock, each second while a code is shown; and the wait before Check Again.
  let nowUs = $state(session.serverNowUs());
  let nowMs = $state(Date.now());
  $effect(() => {
    if (view.kind !== 'shown' && waitUntil === null) return;
    nowUs = session.serverNowUs();
    nowMs = Date.now();
    const timer = setInterval(() => {
      nowUs = session.serverNowUs();
      nowMs = Date.now();
      if (waitUntil !== null && nowMs >= waitUntil) waitUntil = null;
    }, 250);
    return () => clearInterval(timer);
  });
  const left = $derived(view.kind === 'shown' ? timeLeft(view.invitation.expires_us, nowUs) : null);
  const invitation = $derived(view.kind === 'shown' && left !== null ? view.invitation : null);
  const matrix = $derived(invitation ? qrMatrix(pairingText(invitation.payload)) : null);
  async function copy() {
    const current = invitation;
    if (!current) return;
    try {
      await copyInvitation(current.payload);
      if (invitation === current) copyStatus = 'Invitation copied';
    } catch {
      if (invitation === current) copyStatus = 'Could not copy the invitation';
    }
  }
  const side = $derived(matrix ? matrix.length + 2 * QUIET : 0);
  const expired = $derived(view.kind === 'shown' && left === null);
  const name = $derived(people.find((person) => person.id === forId)?.value.name ?? '');
  const waitSeconds = $derived(waitUntil === null ? 0 : Math.max(1, Math.ceil((waitUntil - nowMs) / 1000)));

  // When the control that had the focus goes with the state it belonged to, the focus moves to For.
  let forControl: HTMLSelectElement | undefined = $state();
  let body: HTMLElement | undefined = $state();
  $effect(() => {
    void view;
    void tick().then(() => {
      const active = document.activeElement;
      if (forControl && body && (!active || active === document.body || !active.isConnected)) forControl.focus();
    });
  });
</script>

<SettingsDialog title="Sign In a New Device" name="pairing" {onclose}>
  {#if $connection.down}<SheetOffline />{/if}
  <div class="body" bind:this={body}>
    {#if invitation}
      <p class="pp-text">On the new device, open <span class="mono" data-pairing-origin>{invitation.address ?? invitation.payload.origin}</span> and enter this code, or scan it with the Spywake app.</p>
    {/if}
    <div class="invite" class:plain={!invitation}>
      {#if invitation && matrix}
        <svg class="qr" viewBox="0 0 {side} {side}" role="img" aria-label="QR code for signing in a device as {name}" data-pairing-qr={matrix.length}>
          <rect width={side} height={side} fill="#fff" />
          <path d={qrPath(matrix)} fill="#000" />
        </svg>
      {/if}
      <div class="detail">
        {#if invitation}
          <div class="code" data-pairing-code>{formatCode(invitation.payload.code)}</div>
        {:else}
          <div class="state" data-pairing-state={expired ? 'expired' : view.kind}>
            {#if view.kind === 'issuing'}
              <p class="pp-text" role="status">Making a code for {name}…</p>
            {:else if expired}
              <p class="pp-text" role="status">{PAIRING_EXPIRED}</p>
            {:else if view.kind === 'lost'}
              <p class="pp-text" role="status">{PAIRING_LOST}</p>
            {:else if view.kind === 'unresolved'}
              <p class="pp-text" role="status">{PAIRING_UNRESOLVED}</p>
              <p class="pp-quiet" data-pairing-another-note>{PAIRING_ANOTHER}</p>
            {:else if view.kind === 'too-late'}
              <p class="pp-text" role="status">{PAIRING_TOO_LATE}</p>
            {:else if view.kind === 'failed'}
              <p class="pp-text bad" role="status">{view.text}</p>
            {/if}
          </div>
        {/if}
        <div class="for">
          <label>For
            <select class="pp-select" data-pairing-for value={forId} bind:this={forControl} onchange={choose} disabled={$connection.down}
              aria-disabled={view.kind === 'issuing' ? 'true' : undefined}>
              {#each people as person (person.id)}<option value={person.id}>{person.value.name}</option>{/each}
            </select>
          </label>
          {#if invitation}<span data-pairing-left>· works once, for {left} more</span>{/if}
        </div>
      </div>
    </div>
    {#if invitation}
      <p class="pp-quiet">The QR code holds the server’s address and key with the code, so the app knows it has reached this server.</p>
      <a class="pp-link" href={pairingLink(invitation.payload)}>Open in the Spywake app</a>
      <div role="status">{copyStatus}</div>
    {/if}
    <AwayOffer />
  </div>
  <div class="pp-buttons" data-sheet-buttons>
    {#if invitation}
      <button type="button" class="pp-btn" onclick={copy}>Copy invitation</button>
    {/if}
    {#if view.kind === 'unresolved'}
      {@const invocation = view.invocation}
      <button type="button" class="pp-btn" data-pairing-check disabled={$connection.down || waitUntil !== null}
        onclick={() => ask(invocation)}>{waitUntil !== null ? `Check Again in ${waitSeconds} s` : 'Check Again'}</button>
    {/if}
    {#if view.kind === 'lost' || view.kind === 'failed' || mayExist || expired}
      <button type="button" class="pp-btn" data-pairing-again disabled={$connection.down} onclick={makeAnother}>{view.kind === 'failed' ? 'Try Again' : 'Make Another'}</button>
    {/if}
    <button type="button" class="pp-btn main" data-autofocus data-pairing-done onclick={onclose}>Done</button>
  </div>
</SettingsDialog>

{#if another !== null}
  {@const name = people.find((person) => person.id === another)?.value.name ?? 'this person'}
  <ConfirmSheet name="pairing-another" title={pairingAnotherTitle(name)} confirm="Make Another" onconfirm={startAnother} oncancel={() => { another = null; }}>
    <p>{PAIRING_ANOTHER_CONFIRM}</p>
  </ConfirmSheet>
{/if}

<style>
  .mono {
    font-family: var(--sw-mono);
    font-size: 12.5px;
    color: var(--sw-text);
  }

  .invite {
    display: flex;
    align-items: center;
    gap: 20px;
    margin: var(--sw-6) 0;
  }

  .qr {
    flex: none;
    width: 160px;
    height: 160px;
    border-radius: 6px;
    shape-rendering: crispEdges;
  }

  .code {
    font-family: var(--sw-mono);
    font-size: 21px;
    font-weight: var(--sw-weight-semibold);
    letter-spacing: 0.12em;
    user-select: all;
  }

  .for {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-3);
    margin-top: 10px;
    font-size: 12.5px;
    color: var(--sw-text-2);
  }

  .for label {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
  }

  .state .pp-text,
  .state .pp-quiet {
    margin-top: 0;
  }

  .invite.plain {
    margin-top: var(--sw-4);
  }

  .detail {
    min-width: 0;
  }

  .bad {
    color: #ef7b7b;
  }

  @media (max-width: 699px) {
    .invite {
      flex-direction: column;
      align-items: flex-start;
    }

    .qr {
      width: 200px;
      height: 200px;
      align-self: center;
    }
  }
</style>
