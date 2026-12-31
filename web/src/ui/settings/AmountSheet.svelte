<!--
  Custom… for Keep footage (in days) and Use at most (in GB): one number field, Cancel and
  Set. What it sets goes through the row's own save, so a shorter retention still asks first with the estimate.
-->
<script lang="ts">
  import SettingsDialog from '../SettingsDialog.svelte';

  let { title, unit, help, start, min = 1, max = 100_000, onset, onclose }: {
    title: string;
    /** "days" or "GB". */
    unit: string;
    help: string;
    /** What the field starts with, in `unit`. */
    start: number;
    /** Minimum whole number allowed (default 1). */
    min?: number;
    /** The largest (default 100,000). */
    max?: number;
    /** The amount set, in `unit`: a whole number at least `min`. */
    onset: (amount: number) => void;
    onclose: () => void;
  } = $props();

  // svelte-ignore state_referenced_locally
  let text = $state(start > 0 ? String(start) : '');
  const amount = $derived(Number(text.trim()));
  const valid = $derived(text.trim() !== '' && Number.isInteger(amount) && amount >= min && amount <= max);
  const belowMin = $derived(text.trim() !== '' && Number.isInteger(amount) && amount >= 0 && amount < min);

  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (valid) onset(amount);
  }
</script>

<SettingsDialog {title} name="amount" {onclose}>
  <form onsubmit={submit}>
    <label class="field">
      <span>{help}</span>
      <span class="input">
        <!-- A text field read as text: a number input's bind:value gives a number, or null while it's empty. -->
        <input type="text" inputmode="numeric" pattern="[0-9]*" value={text} oninput={(event) => { text = event.currentTarget.value; }}
          aria-label={`${title}, in ${unit}`} data-autofocus data-amount />
        <span class="unit">{unit}</span>
      </span>
      {#if belowMin}<span class="hint" data-amount-min>Minimum is {min} {unit}.</span>{/if}
    </label>
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="btn" onclick={onclose}>Cancel</button>
      <button type="submit" class="btn main" disabled={!valid} data-amount-set>Set</button>
    </div>
  </form>
</SettingsDialog>

<style>
  .field {
    display: flex;
    flex-direction: column;
    gap: var(--sw-3);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .input {
    display: flex;
    align-items: center;
    gap: var(--sw-3);
  }

  input {
    width: 120px;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
  }

  .unit {
    color: var(--sw-text-2);
  }

  .hint {
    font-size: var(--sw-size-caption);
    color: var(--sw-bad);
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
