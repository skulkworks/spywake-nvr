<!--
  The backup key, shown once: what losing it means in plain words, and Copy and
  Save as a File, one of which has to be pressed before anything is locked to it. Nothing is typed back: the page sends the letters the server asks for. The server makes the key and forgets it:
  closing before the end leaves everything as it was. The content of a dialog, for setting up online storage and for
  Make a New Key….
-->
<script lang="ts">
  import './notifications.css';
  import { onMount } from 'svelte';
  import { useSession } from '../session-context';
  import { action, issue, type EngineContext } from './engine';
  import { placeRefusal } from './event-backup';
  import { NOT_ANSWERING, type RowLine as Line } from './lines';
  import { useCopy } from './on-mac';
  import { KEY_FILE, keyFile, keyGroups, lastOf } from './online-store';
  import RowLine from './RowLine.svelte';

  let { context, again, main, saving = false, line: outer = null, onconfirmed, oncancel }: {
    context: EngineContext;
    /** There is a key already, which older copies still need. */
    again: boolean;
    /** The main button's words. */
    main: string;
    /** What follows the key is being saved. */
    saving?: boolean;
    /** What came of it. */
    line?: Line | null;
    /** The server locks copies to this key from now on. Called again when the main button is pressed again. */
    onconfirmed: () => void;
    oncancel: () => void;
  } = $props();

  const session = useSession();
  const { connection } = session;
  const { copied, copy } = useCopy();
  let key = $state.raw<string | null>(null);
  /** It was copied or saved. */
  let kept = $state(false);
  let busy = $state(false);
  let confirmed = $state(false);
  let line = $state.raw<Line | null>(null);

  onMount(() => void make());

  async function make() {
    if (busy) return;
    busy = true;
    const outcome = await issue(context, (each, signal) => session.client.newBackupKey(each, signal));
    busy = false;
    if (outcome.kind === 'done') {
      key = outcome.value.key;
      kept = false;
    } else if (outcome.kind === 'refused') {
      line = { tone: 'bad', text: placeRefusal(outcome) };
    } else if (outcome.kind !== 'stopped') {
      line = { tone: 'bad', text: NOT_ANSWERING };
    }
  }

  async function confirm(event: SubmitEvent) {
    event.preventDefault();
    if (busy || saving || !key || !kept) return;
    if (confirmed) {
      onconfirmed();
      return;
    }
    const last = lastOf(key);
    busy = true;
    line = null;
    const outcome = await action(context, (each, signal) => session.client.confirmBackupKey(last, each, signal));
    busy = false;
    if (outcome.kind === 'done') {
      confirmed = true;
      onconfirmed();
    } else if (outcome.kind === 'refused' && outcome.code === 'not_found') {
      // The server started again since, or somebody else made one.
      await make();
      line = { tone: 'slow', text: 'The server can’t use that key any more. This is a new one: keep it instead.' };
    } else if (outcome.kind === 'refused') {
      line = { tone: 'bad', text: placeRefusal(outcome) };
    } else if (outcome.kind !== 'stopped') {
      line = { tone: 'bad', text: NOT_ANSWERING };
    }
  }

  async function take() {
    await copy(key!);
    if ($copied) kept = true;
  }

  function save() {
    if (!key) return;
    const made = new Date().toLocaleDateString('en-GB', { day: 'numeric', month: 'long', year: 'numeric' });
    const url = URL.createObjectURL(new Blob([keyFile(key, made)], { type: 'text/plain' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = KEY_FILE;
    link.click();
    kept = true;
    setTimeout(() => URL.revokeObjectURL(url), 1_000);
  }
</script>

<form onsubmit={confirm} data-backup-key-step>
  <p class="text">Only this key opens the online copies. The server doesn’t keep it, so if you lose it, <b>nobody can open them, and nobody can give it to you again</b>.</p>
  <p class="text">Put it in your password manager, or print it and keep it away from the server’s computer.{#if again}{' '}Copies made until now still need the key you have: keep both.{/if}</p>
  {#if key}
    <div class="key" role="group" aria-label="Your backup key" oncopy={() => { kept = true; }} data-backup-key>{#each keyGroups(key) as group, i (i)}<span class:all={i === 0}>{group}</span>{/each}</div>
    <div class="acts">
      <button type="button" class="nf-btn" data-autofocus onclick={() => void take()} data-key-copy>{$copied ? 'Copied' : 'Copy'}</button>
      <button type="button" class="nf-btn" onclick={save} data-key-save>Save as a File</button>
    </div>
    {#if !kept}<p class="nf-note">Copy it or save it to go on.</p>{/if}
  {:else if busy}
    <p class="nf-note" role="status">Making a key…</p>
  {/if}
  {#if line ?? outer}<RowLine line={(line ?? outer)!} />{/if}
  <div class="nf-buttons" data-sheet-buttons>
    <button type="button" class="nf-btn" onclick={oncancel}>Cancel</button>
    <button type="submit" class="nf-btn nf-main" disabled={!key || !kept || busy || saving || $connection.down} data-key-confirm>{main}</button>
  </div>
</form>

<style>
  .text {
    margin: 0 0 var(--sw-4);
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .text b {
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text);
  }

  .key {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 10px;
    padding: 12px 14px;
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
    font-family: var(--sw-mono);
    font-size: 13.5px;
  }

  .key .all {
    flex-basis: 100%;
  }

  .acts {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-3);
    margin-top: var(--sw-4);
  }
</style>
