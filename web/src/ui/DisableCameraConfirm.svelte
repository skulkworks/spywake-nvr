<!--
  The disable confirm: "Disable ‹name›?", what disabling does, Cancel (focused, and what Esc
  does) and Disable. The state control sends the change (`onconfirm`) and closes the sheet with its answer. Disable is
  off while the event socket is down or access is being checked; Cancel always dismisses the sheet, and a Disable
  already sent goes on, its outcome shown in the camera's row.
-->
<script lang="ts">
  import type { CatalogCamera } from './cameras';
  import { DISABLE_TEXT, disableTitle } from './settings-cameras';
  import { useSession } from './session-context';
  import SheetOffline from './settings/SheetOffline.svelte';
  import SettingsDialog from './SettingsDialog.svelte';

  let { camera, busy = false, onconfirm, oncancel }: {
    camera: Pick<CatalogCamera, 'id' | 'name'>;
    /** The Disable is out. */
    busy?: boolean;
    onconfirm: () => void;
    oncancel: () => void;
  } = $props();

  const session = useSession();
  const { connection, access } = session;
  /** Nothing is sent while the event socket is down or access is being checked. */
  const writable = $derived(!$connection.down && $access === 'current');
</script>

<SettingsDialog title={disableTitle(camera.name)} name="disable" onclose={oncancel}>
  {#if $connection.down}<SheetOffline />{/if}
  <p class="text">{DISABLE_TEXT}</p>
  <div class="buttons">
    <button type="button" class="btn" data-autofocus data-dialog-cancel onclick={oncancel}>Cancel</button>
    <button type="button" class="btn accent" data-dialog-disable disabled={busy || !writable} aria-busy={busy}
      onclick={() => { if (!busy && writable) onconfirm(); }}>Disable</button>
  </div>
</SettingsDialog>

<style>
  .text {
    margin: 0;
    color: var(--sw-text-2);
    font-size: var(--sw-size-small);
    line-height: 1.5;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-3);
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
    cursor: pointer;
    touch-action: manipulation;
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .btn.accent {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
    font-weight: var(--sw-weight-semibold);
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
