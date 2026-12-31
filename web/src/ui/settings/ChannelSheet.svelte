<!--
  A channel's sheet: Name with Rename, which
  changes only the name; Sends to, with the kind, "The address, header values and signing secret are kept on the server
  and never shown again." and Replace Receiver…; Delete…. Rename is a form: any 412 is reviewed.
-->
<script lang="ts">
  import { FormDraft, sameValue, type Item, type ItemWriter } from './engine';
  import { emailDetails } from './email-receiver';
  import { mqttDetails } from './mqtt-receiver';
  import { pathField } from './fields';
  import { CHANGED_WHILE_EDITING, DELETED_ELSEWHERE, SAVING, UNCONFIRMED } from './lines';
  import { kindWords, nameProblem } from './notifications';
  import { renameChange, type ChannelValue } from './notification-writes';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { plainKey } from '../keys';
  import SheetOffline from './SheetOffline.svelte';
  import { useSettings } from './context';
  import type { NotificationChannel } from '../../lib/sw/api';

  let { id, writer, current, offline, canWrite, onclose, onreplace, ondelete }: {
    id: string;
    writer: ItemWriter<ChannelValue>;
    /** The channel as the mirror has it now; null when it is gone. */
    current: Item<NotificationChannel> | null;
    offline: boolean;
    canWrite: () => boolean;
    onclose: () => void;
    onreplace: () => void;
    ondelete: (baseline: Item<ChannelValue>) => void;
  } = $props();

  const { phone } = useSettings();

  // svelte-ignore state_referenced_locally
  const draft = new FormDraft<ChannelValue>(writer.begin(), ['name'], (value, key) => pathField(value, key), (value, key, field) => ({ ...value, [key]: field }));
  const title = draft.baseline.value.name;
  let name = $state(draft.draft.name);
  let baseVersion = $state(draft.baseline.version);
  let busy = $state(false);
  let slow = $state(false);
  let line = $state<{ tone: 'bad' | 'slow'; text: string } | null>(null);
  let reviewing = $state<Item<ChannelValue> | null>(null);
  let choice = $state<'theirs' | 'yours'>('theirs');

  /** What the row shows of the channel: the mirror's, or what the sheet opened with when it is gone. */
  const shown = $derived<NotificationChannel>(current?.value ?? draft.baseline.value);
  const gone = $derived(current === null);
  /** The settings of a kind that shows them; the other kinds' are never shown again. */
  const details = $derived(shown.email ? emailDetails(shown.email) : shown.mqtt ? mqttDetails(shown.mqtt) : null);
  const problem = $derived(nameProblem(name));
  const dirty = $derived(name.trim() !== draft.baseline.value.name);
  const elsewhere = $derived(current && current.version !== baseVersion && !sameValue(current.value.name, draft.baseline.value.name));

  function edit(next: string) {
    name = next;
    draft.edit('name', next);
  }

  function review(item: Item<ChannelValue>) {
    reviewing = item;
    choice = 'theirs';
    line = null;
  }

  function useChoice() {
    if (!reviewing) return;
    draft.resolve(reviewing, { name: choice });
    name = draft.draft.name;
    baseVersion = draft.baseline.version;
    reviewing = null;
  }

  async function rename() {
    if (busy || problem || gone || !dirty || !canWrite()) return;
    busy = true;
    line = null;
    const wanted = name.trim();
    const outcome = await writer.save(draft.baseline, renameChange(wanted), (step) => {
      if (step.kind === 'saving') slow = true;
      if (step.kind === 'unclear') line = { tone: 'bad', text: UNCONFIRMED };
    });
    busy = false;
    slow = false;
    switch (outcome.kind) {
      case 'saved': onclose(); return;
      case 'review': review(outcome.current); return;
      case 'conflict':
        if (outcome.current) review(outcome.current);
        else line = { tone: 'slow', text: CHANGED_WHILE_EDITING };
        return;
      case 'gone': line = { tone: 'slow', text: DELETED_ELSEWHERE }; return;
      case 'refused': line = { tone: 'bad', text: `The server didn’t accept this name. ${outcome.message.replace(/\.?$/, '.')}` }; return;
      case 'unclear':
        if (outcome.observed && outcome.observed !== 'gone' && outcome.observed.value.name === wanted) onclose();
        else line = { tone: 'bad', text: outcome.observed === 'gone' ? `${UNCONFIRMED} It isn’t on the server now.` : `${UNCONFIRMED} The server now has “${outcome.observed?.value.name ?? title}”.` };
        return;
      default: return;
    }
  }
</script>

<SettingsDialog {title} name="channel" onclose={() => { if (!busy) onclose(); }}>
  {#if offline}<SheetOffline />{/if}
  {#if gone}
    <p class="nf-review" role="status" data-channel-gone>{DELETED_ELSEWHERE}</p>
  {:else if reviewing}
    <div class="nf-review" data-channel-review>
      <p>{CHANGED_WHILE_EDITING} Choose the name to keep:</p>
      <!-- One Tab stop: the picked side, or Theirs; the arrow keys move between them. -->
      <label class="pick"><input type="radio" name={`channel-review-${id}`} tabindex={choice === 'yours' ? -1 : 0} checked={choice === 'theirs'} onchange={() => { choice = 'theirs'; }} /> Theirs: {reviewing.value.name}</label>
      <label class="pick"><input type="radio" name={`channel-review-${id}`} tabindex={choice === 'yours' ? 0 : -1} checked={choice === 'yours'} onchange={() => { choice = 'yours'; }} /> Yours: {name.trim()}</label>
      <button type="button" class="nf-btn nf-small" data-review-use onclick={useChoice}>Use This</button>
    </div>
  {:else if elsewhere && current}
    <p class="nf-review" role="status">
      {CHANGED_WHILE_EDITING}
      <button type="button" class="nf-link" data-review-open onclick={() => { if (current) review(current); }}>Review Changes</button>
    </p>
  {/if}

  <label class="nf-label" for={`channel-name-${id}`}>Name</label>
  <input id={`channel-name-${id}`} class="nf-field" data-channel-name maxlength="80" value={name} autocomplete="off"
    oninput={(event) => edit(event.currentTarget.value)} onkeydown={(event) => { if (plainKey(event, 'Enter')) void rename(); }} />

  <span class="nf-label">Sends to</span>
  <div class="nf-group" data-channel-receiver>
    <div class="nf-row">
      <span class="nf-row-text">{kindWords(shown.type)}{#if !details}<span class="nf-row-help">{shown.type === 'webhook'
        ? 'The address, header values and signing secret are kept on the server and never shown again.'
        : shown.type === 'pushover'
          ? 'The application token, user key, device and priority are kept on the server and never shown again.'
          : 'The server, topic and token are kept on the server and never shown again.'}</span>{/if}</span>
      <button type="button" class="nf-btn nf-small" data-replace-receiver disabled={busy || offline || gone} onclick={() => { if (canWrite()) onreplace(); }}>{details ? 'Edit…' : 'Replace Receiver…'}</button>
    </div>
    {#if details}
      {#each details as [label, value] (label)}
        <div class="nf-row"><span class="nf-row-text">{label}</span><span class="nf-value">{value}</span></div>
      {/each}
    {:else if shown.type === 'webhook'}
      <div class="nf-row"><span class="nf-row-text">Headers</span><span class="nf-value nf-mono" data-channel-headers>{shown.header_names.length ? shown.header_names.join(', ') : 'None'}</span></div>
      <div class="nf-row"><span class="nf-row-text">Signing secret</span><span class="nf-value" data-channel-secret>{shown.signing_secret_set ? 'Set' : 'Not set'}</span></div>
    {:else if shown.type === 'pushover'}
      <div class="nf-row"><span class="nf-row-text">Application token</span><span class="nf-value" data-channel-app-token>Set</span></div>
      <div class="nf-row"><span class="nf-row-text">User key</span><span class="nf-value" data-channel-user-key>Set</span></div>
    {:else if shown.type === 'ntfy'}
      <div class="nf-row"><span class="nf-row-text">Token</span><span class="nf-value" data-channel-token>{shown.token_set ? 'Set' : 'Not set'}</span></div>
    {/if}
  </div>

  {#if dirty && problem}<p class="nf-note bad">{problem}</p>{/if}
  {#if line}<p class="nf-note {line.tone}" role="status" data-channel-line={line.tone}>{line.text}</p>{/if}
  {#if slow}<p class="nf-note" role="status">{SAVING}</p>{/if}

  <!-- In the order they are seen, which is the order Tab takes: main first on a phone, where they stack. -->
  <div class="nf-buttons" class:nf-stacked={$phone} data-nf-footer>
    {#snippet deleteButton()}
      <button type="button" class="nf-btn nf-quiet nf-left" data-channel-delete disabled={busy || offline || gone}
        onclick={() => { if (canWrite()) ondelete({ version: draft.baseline.version, value: draft.baseline.value }); }}>Delete…</button>
    {/snippet}
    {#snippet cancelButton()}<button type="button" class="nf-btn" data-autofocus disabled={busy} onclick={onclose}>Cancel</button>{/snippet}
    {#snippet renameButton()}<button type="button" class="nf-btn nf-main" data-channel-rename disabled={busy || offline || gone || !dirty || !!problem || !!reviewing} aria-busy={busy} onclick={rename}>Rename</button>{/snippet}
    {#if $phone}{@render renameButton()}{@render cancelButton()}{@render deleteButton()}{:else}{@render deleteButton()}{@render cancelButton()}{@render renameButton()}{/if}
  </div>
</SettingsDialog>

<style>
  .bad {
    color: #ef7b7b;
  }

  .slow {
    color: var(--sw-slow);
  }

  .pick {
    display: flex;
    align-items: center;
    gap: var(--sw-2);
    min-height: 26px;
    color: var(--sw-text-2);
  }

  /* A finger's target on a phone layout, whatever the pointer. */
  @media (max-width: 699px), (pointer: coarse) {
    .pick {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
