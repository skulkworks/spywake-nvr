<!--
  New Key: a key's name, the person it acts for, each camera's Live and Recordings (never
  more than that person may see: the server intersects them on every request), and when it expires. Create Key is a
  secret-issuing action: its secret is shown once, here, with Copy, and never again. Cancel and Esc ask
  first when something was typed. Its requests go with the sheet (`owner.ts`).
  An answer that never arrived: when the server says it made the key already, the secret
  can't be shown, so the sheet looks for the key that attempt made: new since it was sent, with its name, person, expiry
  and cameras, made inside its window. Exactly one can be revoked, after asking; several alike are said, with no revoke.
  When it isn't known whether the key was made (no answer, or "try later" to the repeat), Check Again asks with the same
  key, after any Retry-After, and only Make Another uses a new one, saying the earlier key may exist.
  Just before sending, the person's keys are read from the server, and only a key absent from that list can
  be the one it made; if they can't be read, nothing is sent. Revoke checks the candidates again when it is
  confirmed. 23 hours after the first send its receipt may be gone, so Check Again stops and the sheet points to
  Integration keys; while an earlier key may exist, Make Another asks first.
-->
<script lang="ts">
  import type { IssueKey, PrincipalToken, PutGrant, User } from '../../lib/sw/api';
  import type { Held } from '../accounts';
  import type { CatalogCamera } from '../cameras';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { issue, revoke, type ActionOutcome, type Invocation } from './engine';
  import GrantsTable from './GrantsTable.svelte';
  import { actionLine } from './lines';
  import { useOwner, type Confirmation } from './owner';
  import {
    bareConflict, expiresWords, KEY_ANOTHER, KEY_ANOTHER_CONFIRM, KEY_ANOTHER_TITLE, KEY_BASELINE_FAILED, KEY_EXPIRY, KEY_LOST, KEY_ORPHAN_MOVED,
    KEY_TOO_LATE, KEY_UNRESOLVED, keyCandidates, keyExpiresUs, madeAt, RECEIPT_CHECK_MS, receiptOpen, readTokens, rightsOf, type KeyAttempt,
    type KeyExpiry, type Rights,
    NO_RIGHTS, soundWithPicture,
  } from './people';
  import SheetOffline from './SheetOffline.svelte';
  import './people.css';

  let { people, cameras, initial, onclose }: {
    people: readonly Held<User>[];
    cameras: readonly CatalogCamera[];
    initial: string | null;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const owner = useOwner();
  const { connection, recorder } = session;
  const peopleStore = session.people;
  const timeZone = $derived($recorder?.info.timezone);

  // svelte-ignore state_referenced_locally
  let forId = $state(initial && people.some((person) => person.id === initial) ? initial : (people[0]?.id ?? ''));
  let name = $state('');
  let expires = $state<KeyExpiry>('never');
  let draft = $state.raw<ReadonlyMap<string, Rights>>(new Map());

  type Phase =
    /** `retry`: the keys couldn't be read before sending, so Create Key says Try Again. */
    | { readonly kind: 'form'; readonly line: string | null; readonly retry?: boolean }
    | { readonly kind: 'issuing' }
    | { readonly kind: 'secret'; readonly name: string; readonly secret: string }
    /** Made already (`already_issued`), its secret lost: find the key that attempt made. */
    | { readonly kind: 'lost'; readonly attempt: KeyAttempt }
    /** Not known whether it was made: Check Again resumes `invocation`, with its key, until `sentMs` + 23 hours. */
    | { readonly kind: 'unresolved'; readonly attempt: KeyAttempt; readonly body: IssueKey; readonly invocation: Invocation; readonly line: string | null; readonly sentMs: number }
    /** Unresolved past the receipt window: it can't be asked about any more. */
    | { readonly kind: 'too-late' };
  let phase = $state.raw<Phase>({ kind: 'form', line: null });
  let copied = $state(false);
  let discarding = $state(false);
  /** When Check Again may ask (a Retry-After), by this browser's clock in ms; null when it may now. */
  let waitUntil = $state<number | null>(null);
  let nowMs = $state(Date.now());
  $effect(() => {
    if (waitUntil === null) return;
    nowMs = Date.now();
    const timer = setInterval(() => {
      nowMs = Date.now();
      if (waitUntil !== null && nowMs >= waitUntil) waitUntil = null;
    }, 250);
    return () => clearInterval(timer);
  });
  const waitSeconds = $derived(waitUntil === null ? 0 : Math.max(1, Math.ceil((waitUntil - nowMs) / 1000)));

  const person = $derived(people.find((each) => each.id === forId)?.value ?? null);
  /** What the person may see: a key never sees more (an admin may see everything). */
  const allowed = (cameraId: string, which: keyof Rights) => person?.role === 'admin' || rightsOf(person?.grants, cameraId)[which];
  const rights = (cameraId: string): Rights => {
    const wanted = draft.get(cameraId) ?? NO_RIGHTS;
    return soundWithPicture({ live: wanted.live && allowed(cameraId, 'live'), playback: wanted.playback && allowed(cameraId, 'playback'), sound: wanted.sound && allowed(cameraId, 'sound'), talk: false });
  };
  const grants = $derived.by((): PutGrant[] => cameras.map((camera) => {
    const { live, playback, sound } = rights(camera.id);
    return { camera_id: camera.id, live, playback, ...(sound && { sound }) };
  }).filter((grant) => grant.live || grant.playback));
  const dirty = $derived(name.trim() !== '' || draft.size > 0 || expires !== 'never');
  const ready = $derived(name.trim() !== '' && grants.length > 0 && !$connection.down);

  function change(cameraId: string, which: keyof Rights, on: boolean) {
    const next = new Map(draft);
    next.set(cameraId, { ...(draft.get(cameraId) ?? NO_RIGHTS), [which]: on });
    draft = next;
  }

  /**
   * Create Key, or Make Another: a new action with a new key, from what the form has now. The person's keys are read
   * from the server first, with the sheet's lifetime: only a key absent from that list can be what it makes.
   * If they can't be read, nothing is sent.
   */
  async function create() {
    if (!ready || !owner.canWrite()) return;
    const body: IssueKey = { user_id: forId, name: name.trim(), expires_us: keyExpiresUs(expires, session.serverNowUs()), grants };
    phase = { kind: 'issuing' };
    orphan = null;
    orphanLine = null;
    const life = owner.lifetime();
    const before = await readTokens((page, signal) => session.client.keys(page, signal), body.user_id, life);
    if (before === 'stopped' || owner.closed) return;
    if (!before) {
      phase = { kind: 'form', line: KEY_BASELINE_FAILED, retry: true };
      return;
    }
    const attempt: KeyAttempt = {
      userId: body.user_id, name: body.name, expiresUs: body.expires_us ?? null, grants: body.grants,
      before: new Set(before.map((key) => key.id)), sinceUs: session.serverNowUs(), untilUs: null,
    };
    void send(body, attempt, Date.now());
  }

  /** Sends the attempt: with `resume`, asks about the unresolved one again (until its receipt could be gone). */
  async function send(body: IssueKey, attempt: KeyAttempt, sentMs: number, resume?: Invocation) {
    if (!owner.canWrite()) return;
    waitUntil = null;
    if (resume && !receiptOpen(sentMs, Date.now())) {
      phase = { kind: 'too-late' };
      return;
    }
    phase = { kind: 'issuing' };
    orphan = null;
    orphanLine = null;
    const outcome = await issue(owner.engine, (each, signal) => session.client.issueKey(body, each, signal),
      { ...(resume ? { resume } : {}), unresolved: bareConflict });
    if (owner.closed) return;
    const done = { ...attempt, untilUs: session.serverNowUs() };
    const unresolved = (line: string | null, invocation: Invocation, waitMs?: number) => {
      phase = { kind: 'unresolved', attempt: done, body, invocation, line, sentMs };
      if (waitMs) waitUntil = Date.now() + waitMs;
    };
    if (outcome.kind === 'done' && outcome.value.token) {
      phase = { kind: 'secret', name: outcome.value.item.value.name, secret: outcome.value.token };
    } else if (outcome.kind === 'done' || outcome.kind === 'already-issued') {
      phase = { kind: 'lost', attempt: done };
    } else if (outcome.kind === 'pending') {
      unresolved(null, outcome.invocation);
    } else if (outcome.kind === 'unclear' && outcome.invocation) {
      unresolved(null, outcome.invocation, outcome.retryAfterMs);
    } else if (resume && (outcome.kind === 'offline' || outcome.kind === 'forbidden' || outcome.kind === 'unclear')) {
      // Asking again didn't settle it: still unresolved, with the same key.
      unresolved(actionLine(outcome, () => '')?.text ?? null, resume);
    } else if (outcome.kind === 'stopped') {
      onclose();
    } else {
      phase = { kind: 'form', line: actionLine(outcome, () => '')?.text ?? 'The server didn’t make the key.' };
    }
  }
  // Unresolved past the receipt window: no more checking.
  $effect(() => {
    if (phase.kind !== 'unresolved') return;
    const open = phase;
    const timer = setTimeout(() => {
      if (phase === open) {
        phase = { kind: 'too-late' };
        waitUntil = null;
      }
    }, Math.max(0, open.sentMs + RECEIPT_CHECK_MS - Date.now()));
    return () => clearTimeout(timer);
  });
  /** Make Another while an earlier key may exist (unresolved, or past checking): asks first. */
  let anotherKey = $state(false);
  function makeAnother() {
    if (phase.kind === 'unresolved' || phase.kind === 'too-late') anotherKey = true;
    else void create();
  }

  async function copy(secret: string) {
    try {
      await navigator.clipboard.writeText(secret);
      copied = true;
    } catch {
      copied = false;
    }
  }

  // A lost answer: the key that attempt made, if it can be told apart.
  const candidates = $derived(phase.kind === 'lost' && $peopleStore ? keyCandidates($peopleStore.keys.values(), phase.attempt) : { kind: 'none' as const });
  type Orphan = { readonly key: Held<PrincipalToken>; readonly state: 'asking' | 'revoking' | 'revoked' | 'gone' | 'failed'; readonly line?: string };
  let orphan = $state.raw<Orphan | null>(null);
  /** Revoke was confirmed, but the key shown was no longer the only candidate: nothing was revoked. */
  let orphanLine = $state<string | null>(null);
  /** The open Revoke confirmation's own lifetime. */
  let revoking: Confirmation | null = null;
  function askRevoke(key: Held<PrincipalToken>) {
    revoking?.end();
    revoking = owner.confirmation();
    orphanLine = null;
    orphan = { key, state: 'asking' };
  }
  function cancelRevoke() {
    revoking?.end();
    revoking = null;
    orphan = null;
  }
  /**
   * Revoke, confirmed: the candidates are checked again from the server first. If the key shown is
   * no longer the only one the attempt may have made, or is gone, it says so and nothing is sent.
   */
  async function revokeOrphan() {
    const asked = orphan;
    const confirmation = revoking;
    if (!asked || !confirmation?.alive || !owner.canWrite() || phase.kind !== 'lost') return;
    const attempt = phase.attempt;
    orphan = { ...asked, state: 'revoking' };
    const keys = await readTokens((page, signal) => session.client.keys(page, signal), attempt.userId, confirmation);
    if (keys === 'stopped' || !confirmation.alive) return;
    if (!keys) {
      orphan = { ...asked, state: 'failed', line: 'Couldn’t check the keys just now, so it wasn’t revoked.' };
      return;
    }
    const now = keyCandidates(keys, attempt);
    if (now.kind !== 'one' || now.key.id !== asked.key.id) {
      confirmation.end();
      revoking = null;
      orphan = null;
      orphanLine = now.kind === 'none' ? 'It isn’t listed any more, so nothing was revoked.' : KEY_ORPHAN_MOVED;
      return;
    }
    const outcome: ActionOutcome<null> = await revoke(confirmation.engine, (signal) => session.client.revokeKey(asked.key.id, signal));
    if (owner.closed) return;
    if (revoking === confirmation) revoking = null;
    confirmation.end();
    if (outcome.kind === 'done') orphan = { ...asked, state: 'revoked' };
    else if (outcome.kind === 'gone') orphan = { ...asked, state: 'gone' };
    else if (outcome.kind !== 'stopped') orphan = { ...asked, state: 'failed', line: actionLine(outcome, () => 'it still there')?.text ?? 'The server didn’t revoke it.' };
  }
  const orphanWords = (key: Held<PrincipalToken>) => `made ${madeAt(key.value.created_us, timeZone)} · ${expiresWords(key.value.expires_us, session.serverNowUs(), timeZone)}`;

  function close() {
    if (phase.kind === 'form' && dirty) discarding = true;
    else if (phase.kind !== 'issuing') onclose();
  }
</script>

<SettingsDialog title={phase.kind === 'secret' ? `${phase.name}’s key` : 'New Key'} name="new-key" onclose={close}>
  {#if $connection.down}<SheetOffline />{/if}
  {#if phase.kind === 'secret'}
    <p class="pp-text">Copy it now: this is the only time it’s shown. Paste it into the other service; it can never change this server’s settings.</p>
    <div class="secret">
      <code data-key-secret>{phase.secret}</code>
      <button type="button" class="pp-btn" data-key-copy onclick={() => copy(phase.kind === 'secret' ? phase.secret : '')}>{copied ? 'Copied' : 'Copy'}</button>
    </div>
    <div class="pp-buttons" data-sheet-buttons>
      <button type="button" class="pp-btn main" data-autofocus onclick={onclose}>Done</button>
    </div>
  {:else if phase.kind === 'lost'}
    <p class="pp-text" role="status" data-key-lost>{KEY_LOST}</p>
    {#if orphanLine}<p class="pp-text bad" role="status" data-key-orphan-moved>{orphanLine}</p>{/if}
    {#if orphan && orphan.state !== 'asking'}
      <ul class="orphans">
        <li data-key-orphan={orphan.key.id} data-orphan-state={orphan.state}>
          <span class="orphan"><strong>{orphan.key.value.name}</strong> <span class="pp-quiet">{orphanWords(orphan.key)}</span></span>
          {#if orphan.state === 'revoking'}<span class="pp-quiet" role="status">Revoking…</span>
          {:else if orphan.state === 'revoked'}<span role="status">Revoked.</span>
          {:else if orphan.state === 'gone'}<span role="status">It was already gone.</span>
          {:else}
            {@const failed = orphan}
            <span class="bad" role="status">{failed.line}</span>
            <button type="button" class="pp-btn" data-orphan-again disabled={$connection.down} onclick={() => { askRevoke(failed.key); void revokeOrphan(); }}>Try Again</button>
          {/if}
        </li>
      </ul>
    {:else if candidates.kind === 'one'}
      {@const key = candidates.key}
      <ul class="orphans">
        <li data-key-orphan={key.id}>
          <span class="orphan"><strong>{key.value.name}</strong> <span class="pp-quiet">{orphanWords(key)}</span></span>
          <button type="button" class="pp-btn danger" aria-label="Revoke {key.value.name}" data-orphan-revoke disabled={$connection.down}
            onclick={() => askRevoke(key)}>Revoke…</button>
        </li>
      </ul>
    {:else if candidates.kind === 'alike'}
      <p class="pp-quiet" data-key-alike>These keys were made at about the same time and can’t be told apart, so none is offered here. Check Integration keys and revoke the one you don’t need.</p>
      <ul class="orphans">
        {#each candidates.keys as key (key.id)}
          <li data-key-orphan={key.id}><span class="orphan"><strong>{key.value.name}</strong> <span class="pp-quiet">{orphanWords(key)}</span></span></li>
        {/each}
      </ul>
    {:else}
      <p class="pp-quiet" data-key-none>No key like it is listed yet. If one appears under Integration keys, revoke it there.</p>
    {/if}
    <div class="pp-buttons" data-sheet-buttons>
      <button type="button" class="pp-btn" data-key-again disabled={!ready} onclick={create}>Make Another</button>
      <button type="button" class="pp-btn main" data-autofocus onclick={onclose}>Done</button>
    </div>
  {:else if phase.kind === 'too-late'}
    <p class="pp-text" role="status" data-key-too-late>{KEY_TOO_LATE}</p>
    <div class="pp-buttons" data-sheet-buttons>
      <button type="button" class="pp-btn" data-key-again disabled={!ready} onclick={makeAnother}>Make Another</button>
      <button type="button" class="pp-btn main" data-autofocus onclick={onclose}>Done</button>
    </div>
  {:else if phase.kind === 'unresolved'}
    {@const unresolved = phase}
    <p class="pp-text" role="status" data-key-unresolved>{KEY_UNRESOLVED}</p>
    {#if unresolved.line}<p class="pp-text bad">{unresolved.line}</p>{/if}
    <p class="pp-quiet" data-key-another-note>{KEY_ANOTHER}</p>
    <div class="pp-buttons" data-sheet-buttons>
      <button type="button" class="pp-btn" data-key-check disabled={$connection.down || waitUntil !== null}
        onclick={() => send(unresolved.body, unresolved.attempt, unresolved.sentMs, unresolved.invocation)}>{waitUntil !== null ? `Check Again in ${waitSeconds} s` : 'Check Again'}</button>
      <button type="button" class="pp-btn" data-key-again disabled={!ready} onclick={makeAnother}>Make Another</button>
      <button type="button" class="pp-btn main" data-autofocus onclick={onclose}>Done</button>
    </div>
  {:else}
    <label class="pp-field"><span>Name</span>
      <input class="pp-input" data-key-name bind:value={name} maxlength="256" placeholder="Home Assistant" data-autofocus />
    </label>
    <label class="pp-field"><span>For</span>
      <select class="pp-select" data-key-for bind:value={forId}>
        {#each people as each (each.id)}<option value={each.id}>{each.value.name}</option>{/each}
      </select>
    </label>
    <div class="pp-field"><span>What it can see</span></div>
    <div class="table">
      <GrantsTable name="key" {cameras} {rights} onchange={change} disabled={(cameraId, which) => !allowed(cameraId, which)} />
    </div>
    {#if person?.role === 'viewer'}
      <p class="pp-quiet">A key never sees more than {person.name} can.</p>
    {/if}
    <label class="pp-field"><span>Expires</span>
      <select class="pp-select" data-key-expires bind:value={expires}>
        {#each KEY_EXPIRY as choice (choice.id)}<option value={choice.id}>{choice.label}</option>{/each}
      </select>
    </label>
    {#if phase.kind === 'form' && phase.line}<p class="pp-text bad" role="status" data-key-line>{phase.line}</p>{/if}
    <div class="pp-buttons" data-sheet-buttons>
      <button type="button" class="pp-btn" disabled={phase.kind === 'issuing'} onclick={close}>Cancel</button>
      <button type="button" class="pp-btn main" data-key-create disabled={!ready || phase.kind === 'issuing'} aria-busy={phase.kind === 'issuing'}
        onclick={create}>{phase.kind === 'issuing' ? 'Creating…' : phase.kind === 'form' && phase.retry ? 'Try Again' : 'Create Key'}</button>
    </div>
  {/if}
</SettingsDialog>

{#if discarding}
  <ConfirmSheet name="discard-key" title="Discard this key?" confirm="Discard" onconfirm={() => { discarding = false; onclose(); }}
    oncancel={() => { discarding = false; }}>
    <p>What you typed isn’t kept.</p>
  </ConfirmSheet>
{/if}

{#if orphan?.state === 'asking'}
  {@const asked = orphan}
  <ConfirmSheet name="revoke-orphan" title="Revoke {asked.key.value.name}, created {madeAt(asked.key.value.created_us, timeZone)}?" confirm="Revoke Key" danger
    onconfirm={revokeOrphan} oncancel={cancelRevoke}>
    <p>Anything using it stops working.</p>
  </ConfirmSheet>
{/if}

{#if anotherKey}
  <ConfirmSheet name="key-another" title={KEY_ANOTHER_TITLE} confirm="Make Another" onconfirm={() => { anotherKey = false; void create(); }}
    oncancel={() => { anotherKey = false; }}>
    <p>{KEY_ANOTHER_CONFIRM}</p>
  </ConfirmSheet>
{/if}

<style>
  .table {
    margin: 0 0 var(--sw-5);
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-card);
    overflow: hidden;
    max-height: 260px;
    overflow-y: auto;
  }

  .secret {
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    padding: 10px 12px;
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
  }

  .secret code {
    flex: 1;
    min-width: 0;
    font-family: var(--sw-mono);
    font-size: 12.5px;
    word-break: break-all;
    user-select: all;
  }

  .orphans {
    margin: 0 0 var(--sw-4);
    padding: 0;
    list-style: none;
  }

  .orphans li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-4);
    padding: 8px 0;
    border-top: 1px solid var(--sw-hairline);
    font-size: var(--sw-size-small);
  }

  .orphan {
    min-width: 0;
  }

  .orphan .pp-quiet {
    margin: 0;
  }

  .bad {
    color: #ef7b7b;
  }
</style>
