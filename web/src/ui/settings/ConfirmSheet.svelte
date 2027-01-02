<!--
  The confirm sheet: a question for a title, what will happen in plain words, Cancel and the
  main button ("Delete Older Footage" in red, "Stop Recording", "Change Location"). It closes with Cancel, Esc or the
  scrim, always, offline included; a request already sent goes on and its outcome is the caller's, for the row.
  While the main action runs the button says so and nothing else is sent. While the event socket
  is down or access is being checked the main button is off and `onconfirm` is never called, and the sheet says why.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import SheetOffline from './SheetOffline.svelte';

  let { title, confirm, cancel = 'Cancel', danger = false, busy = false, wide = false, onconfirm, oncancel, children, name = 'confirm' }: {
    title: string;
    /** The main button's words. */
    confirm: string;
    /** The other button's, where "Cancel" would say too little. */
    cancel?: string;
    /** Red, for a change that deletes footage. */
    danger?: boolean;
    /** The main action is under way. */
    busy?: boolean;
    /** A wider sheet, for one with more in it than words. */
    wide?: boolean;
    onconfirm: () => void;
    oncancel: () => void;
    /** What will happen: from the server's estimate where there is one. */
    children: Snippet;
    name?: string;
  } = $props();

  const { connection, access } = useSession();
  /** Nothing is sent while the event socket is down or this person's access is being checked. */
  const writable = $derived(!$connection.down && $access === 'current');

  function confirmNow() {
    if (busy || !writable) return;
    onconfirm();
  }
</script>

<SettingsDialog {title} {name} {wide} onclose={oncancel}>
  {#if $connection.down}<SheetOffline />{/if}
  <div class="text">{@render children()}</div>
  <div class="buttons" data-sheet-buttons>
    <button type="button" class="btn" data-autofocus data-dialog-cancel onclick={oncancel}>{cancel}</button>
    <button type="button" class="btn main" class:danger disabled={busy || !writable} aria-busy={busy} data-confirm onclick={confirmNow}>{confirm}</button>
  </div>
</SettingsDialog>

<style>
  .text {
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .text :global(p) {
    margin: 0 0 10px;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
    margin-top: var(--sw-6);
  }

  .btn {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .btn.main {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  .btn.danger {
    background: var(--sw-danger);
    color: #fff;
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
