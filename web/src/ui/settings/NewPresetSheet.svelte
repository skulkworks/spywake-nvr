<!--
  New Preset…: a name, Cancel and Create. The preset is made with no values of its own (it
  changes nothing until it sets some), under a new ID with `If-None-Match: *` (4.6 Create), and its page opens.
-->
<script lang="ts">
  import SettingsDialog from '../SettingsDialog.svelte';
  import { useSession } from '../session-context';
  import { useSettings } from './context';
  import { create } from './engine';
  import { actionLine, type RowLine as Line } from './lines';
  import { presetCreate } from './recording-writes';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import SheetOffline from './SheetOffline.svelte';

  let { parent, onclose, oncreated }: { parent: Scope; onclose: () => void; oncreated: (id: string) => void } = $props();

  const session = useSession();
  const settings = useSettings();
  const { connection } = settings;
  // svelte-ignore state_referenced_locally
  const scope = parent.child();
  $effect(() => () => scope.end());
  /** One ID for the whole attempt: sending it again after no answer finds the preset made the first time. */
  const id = crypto.randomUUID();
  let name = $state('');
  let busy = $state(false);
  let line = $state.raw<Line | null>(null);
  const trimmed = $derived(name.trim());
  const valid = $derived(trimmed.length > 0 && trimmed.length <= 64);

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !valid || !settings.canWrite()) return;
    busy = true;
    line = null;
    const outcome = await create(scope.context(settings.engine), presetCreate(session.client, id, trimmed));
    if (!scope.alive) return;
    busy = false;
    if (outcome.kind === 'done' || outcome.kind === 'exists' || (outcome.kind === 'unclear' && outcome.observed && outcome.observed !== 'gone')) {
      oncreated(id);
      return;
    }
    line = actionLine(outcome, (item) => `“${item.value.name}”`);
  }
</script>

<SettingsDialog title="New Preset" name="new-preset" {onclose}>
  {#if $connection.down}<SheetOffline />{/if}
  <form onsubmit={save}>
    <label class="field">
      <span>Name</span>
      <input type="text" bind:value={name} maxlength="64" autocomplete="off" spellcheck="false" placeholder="Around events, 30 days" data-autofocus data-preset-name />
    </label>
    <p class="help">A preset sets several values at once for the cameras that follow it. It starts with none of its own, so it changes nothing until you set some.</p>
    {#if line}<RowLine {line} />{/if}
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="btn" onclick={onclose}>Cancel</button>
      <button type="submit" class="btn main" disabled={busy || !valid || $connection.down} data-preset-create>Create</button>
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
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
  }

  .help {
    margin: var(--sw-3) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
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

  .btn.main {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  @media (pointer: coarse) {
    .btn,
    input {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
