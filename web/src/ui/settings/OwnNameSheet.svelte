<!--
  Choose or change the name: one field that says while typing, after a pause, whether the name can be had, what becomes of
  the old one, and that a name is public. The answer counts only for the text it was asked about.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { OwnName, OwnNameCheck } from '../../lib/sw/api';
  import { describe } from '../../lib/sw/control';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import type { RowLine as Line } from './lines';
  import { changeText, checkText, LEAVES_TEXT, nextText, PAUSE_MS, PUBLIC_TEXT, RULES_TEXT, SHORTEST } from './own-name';
  import RowLine from './RowLine.svelte';
  import SheetOffline from './SheetOffline.svelte';

  let { own, start, sending, refused, leaves, onchoose, onedit, onclose }: {
    own: OwnName;
    /** What the field has at first: a former name to take back. */
    start: string;
    /** The choice is on its way. */
    sending: boolean;
    /** Why the choice wasn't made. */
    refused: Line | null;
    /** The page is open at the name that goes. */
    leaves: boolean;
    onchoose: (name: string) => void;
    onedit: () => void;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const { connection, access } = session;
  // svelte-ignore state_referenced_locally
  let typed = $state(start);
  let answer = $state.raw<OwnNameCheck | null>(null);
  let failed = $state.raw<Line | null>(null);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let asking: AbortController | undefined;

  const wanted = $derived(typed.trim().toLowerCase());
  const said = $derived(answer ? checkText(answer) : null);
  const waiting = $derived(wanted.length >= SHORTEST && !answer && !failed);
  const can = $derived(!sending && !$connection.down && $access === 'current' && said?.can === true && answer?.name === wanted);

  function drop() {
    clearTimeout(timer);
    asking?.abort();
    asking = undefined;
  }

  async function ask(name: string) {
    const controller = new AbortController();
    asking = controller;
    const result = await session.client.checkOwnName(name, controller.signal);
    if (controller.signal.aborted) return;
    asking = undefined;
    if (result.ok) answer = result.value;
    else if (result.kind === 'api' && result.status === 429) failed = { tone: 'bad', text: 'That was a lot of names. Try again in an hour.' };
    else failed = { tone: 'bad', text: describe(result) };
  }

  function look(pause: number) {
    drop();
    answer = failed = null;
    const name = wanted;
    if (name.length >= SHORTEST) timer = setTimeout(() => { void ask(name); }, pause);
  }

  function edited() {
    onedit();
    look(PAUSE_MS);
  }

  // A former name is there at once.
  look(0);
  onDestroy(drop);

  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (can) onchoose(wanted);
  }

  const change = $derived(changeText(own));
</script>

<SettingsDialog title={change ? 'Change your own name' : 'Choose your own name'} name="own-name" {onclose}>
  {#if $connection.down}<SheetOffline />{/if}
  <form onsubmit={submit}>
    <label>
      Name
      <span class="field">
        <input class="nf-field" type="text" name="own-name" maxlength="60" autocomplete="off" autocapitalize="none" autocorrect="off" spellcheck={false}
          aria-describedby="own-name-answer" bind:value={typed} oninput={edited} disabled={sending} data-autofocus />
        <span class="domain">.spywake.me</span>
      </span>
    </label>
    <div id="own-name-answer" class="answer" aria-live="polite" data-own-answer={answer?.result ?? (failed ? 'failed' : waiting ? 'checking' : 'none')}>
      {#if refused}<RowLine line={refused} />
      {:else if failed}<RowLine line={failed} />
      {:else if said?.line.tone === 'bad'}<RowLine line={said.line} />
      {:else if said}<p class="quiet good">{said.line.text}</p>
      {:else if waiting}<p class="quiet">Checking…</p>
      {:else}<p class="quiet">{RULES_TEXT}</p>{/if}
    </div>
    <div class="text">
      <p>{PUBLIC_TEXT}</p>
      {#if change}<p>{change}</p>{/if}
      <p>{nextText}</p>
      {#if leaves}<p>{LEAVES_TEXT}</p>{/if}
    </div>
    <div class="actions" data-sheet-buttons>
      <button type="button" class="nf-btn" disabled={sending} onclick={onclose}>Cancel</button>
      <button type="submit" class="nf-btn nf-main" disabled={!can} aria-busy={sending}>{sending ? 'Choosing…' : change ? 'Change Name' : 'Choose Name'}</button>
    </div>
  </form>
</SettingsDialog>

<style>
  form {
    display: grid;
    gap: var(--sw-4);
  }

  label {
    display: grid;
    gap: var(--sw-2);
  }

  .field {
    display: flex;
    align-items: center;
    gap: var(--sw-2);
  }

  .field input {
    flex: 1 1 auto;
    min-width: 0;
  }

  .domain {
    flex: none;
    color: var(--sw-text-2);
  }

  /* Two lines, so that the sheet doesn't jump with every answer. */
  .answer {
    min-height: 2.9em;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
  }

  .answer :global(p) { margin: 0; }
  .quiet { color: var(--sw-text-2); }
  .quiet.good { color: var(--sw-text); }

  .text {
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .text p { margin: 0 0 var(--sw-3); }

  .actions {
    display: flex;
    gap: var(--sw-2);
    justify-content: flex-end;
  }
</style>
