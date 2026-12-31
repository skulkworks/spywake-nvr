<!--
  Rename… on a camera's page and a preset's: one name field, Cancel and Save. The name alone is written
  (`renameChange`), from the camera item the sheet opened on; a change elsewhere to anything else is no conflict,
  and a change to the name is shown with the name it has now. While the server isn't answering, Save is out of reach.
-->
<script lang="ts" generics="T extends { name: string }">
  import { untrack } from 'svelte';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { renameChange } from './camera-writes';
  import { useSettings } from './context';
  import type { Baseline, ItemWriter } from './engine';
  import { outcomeLine, type RowLine as Line } from './lines';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import SheetOffline from './SheetOffline.svelte';

  let { writer, scope, onclose, title = 'Rename Camera', help = 'Shown on every device signed in to this server.' }: {
    /** The sheet's own writer (a camera's, a preset's), bound to `scope`. */
    writer: ItemWriter<T>;
    /** The sheet's scope: once it ends (Cancel, the page going), its save's answer is ignored. */
    scope: Scope;
    onclose: () => void;
    title?: string;
    help?: string;
  } = $props();
  const sheet = untrack(() => scope);

  const settings = useSettings();
  const { connection } = settings;
  // The baseline is taken as the sheet opens.
  const baseline: Baseline<T> = untrack(() => writer).begin();
  let name = $state(baseline.seen?.name ?? baseline.value.name);
  let busy = $state(false);
  let line = $state.raw<Line | null>(null);
  const trimmed = $derived(name.trim());
  const valid = $derived(trimmed.length > 0 && trimmed.length <= 64);

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !valid || !settings.canWrite()) return;
    if (trimmed === (baseline.seen ?? baseline.value).name) {
      onclose();
      return;
    }
    busy = true;
    line = null;
    const outcome = await writer.save(baseline, renameChange<T>(trimmed), undefined, 'Name');
    // A sheet that was cancelled meanwhile is gone: its answer closes nothing (a newer sheet may be open).
    if (!sheet.alive) return;
    busy = false;
    if (outcome.kind === 'saved' || outcome.kind === 'stopped' || outcome.kind === 'forbidden') {
      onclose();
      return;
    }
    line = outcomeLine(outcome, { say: (value) => `“${value.name}”`, shown: writer.shown?.value ?? baseline.value });
  }
</script>

<SettingsDialog {title} name="rename" {onclose}>
  {#if $connection.down}<SheetOffline />{/if}
  <form onsubmit={save}>
    <label class="field">
      <span>Name</span>
      <input type="text" bind:value={name} maxlength="64" autocomplete="off" spellcheck="false" data-autofocus data-rename-name />
    </label>
    <p class="help">{help}</p>
    {#if line}<RowLine {line} />{/if}
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="btn" onclick={onclose}>Cancel</button>
      <button type="submit" class="btn main" disabled={busy || !valid || $connection.down} data-rename-save>Save</button>
    </div>
  </form>
</SettingsDialog>

<style>
  .field {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  input {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-body);
  }

  .help {
    margin: var(--sw-3) 0 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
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

  @media (pointer: coarse) {
    .btn,
    input {
      min-height: var(--sw-hit-touch);
    }
  }

  @media (max-width: 699px) {
    .buttons {
      flex-direction: column-reverse;
    }
  }
</style>
