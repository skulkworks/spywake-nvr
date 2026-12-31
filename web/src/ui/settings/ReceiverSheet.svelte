<!--
  A channel's whole receiver: to add
  a place to send to (with its name), or to replace an existing channel's receiver. Kind (Email, Pushover, ntfy, Webhook or MQTT);
  MQTT's broker, login and topics,
  a webhook's address, headers and signing secret, ntfy's server, topic and token, or Pushover's application token,
  user key, device and priority. Email and MQTT open with their saved settings and an empty credential field. Header names come
  back with empty values. The sheet says which secrets are cleared if left empty, and that notifications waiting for
  the old receiver are cancelled.
  Draft secrets live in the sheet. Save hands the submitted receiver to its writer's adapter until the write settles.
  The engine's item, history and outcomes hold public details.
  Replace Receiver is never sent again by itself: any 412, a version the person didn't see, or an unclear save that
  then finds a version the person didn't review shows the review (the channel's public details now), and only Replace
  Receiver Anyway sends again.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { ChannelType, NotificationChannel, PutNotificationChannel } from '../../lib/sw/api';
  import type { Control, Result } from '../../lib/sw/control';
  import { create, Lifetime, type ItemWriter, type EngineContext, type Item, type Progress } from './engine';
  import { Scope } from './scope';
  import { DELETED_ELSEWHERE, SAVING, UNCONFIRMED } from './lines';
  import { channelKinds, channelLine, clearedWords, emptyReceiver, nameProblem, PUSHOVER_PRIORITIES, receiverProblem, receiverSettings, type ReceiverDraft } from './notifications';
  import { editEmail, emailDetails } from './email-receiver';
  import { receiverWriter, type ChannelValue } from './notification-writes';
  import SettingsDialog from '../SettingsDialog.svelte';
  import SheetOffline from './SheetOffline.svelte';
  import Segmented from './Segmented.svelte';
  import EmailReceiverFields from './EmailReceiverFields.svelte';
  import MqttReceiverFields from './MqttReceiverFields.svelte';
  import { editMqtt, mqttDetails } from './mqtt-receiver';
  import { useSettings } from './context';

  let { id, writer, current, capabilities, engine, client, offline, canWrite, onclose, ondone }: {
    /** The channel's ID, or the new one's. */
    id: string;
    /** The page's writer for the channel when replacing its receiver (what the person sees as it opens); null when adding one. */
    writer: ItemWriter<ChannelValue> | null;
    /** The channel as the mirror has it now (replacing); null when it is gone or new. */
    current: Item<NotificationChannel> | null;
    /** The server's capabilities: a kind that needs one is offered only with it. */
    capabilities: readonly string[];
    engine: EngineContext;
    client: Control;
    offline: boolean;
    canWrite: () => boolean;
    onclose: () => void;
    /** Done: with the version a replaced receiver made (null for a new channel). */
    ondone: (version: number | null) => void;
  } = $props();

  // svelte-ignore state_referenced_locally
  const isNew = writer === null;
  const { phone } = useSettings();
  const LET_GO: Result<never> = { ok: false, kind: 'network', message: 'The sheet closed.' };
  // What the person is replacing: the channel as they saw it when the sheet opened, moved only by a review.
  // svelte-ignore state_referenced_locally
  let baseline = $state.raw<Item<ChannelValue> | null>(writer ? (() => { const b = writer.begin(); return { version: b.version, value: b.value }; })() : null);
  const before = $derived<NotificationChannel | null>(baseline?.value ?? null);
  // svelte-ignore state_referenced_locally
  const editing = baseline?.value.type === 'email' || baseline?.value.type === 'mqtt' ? baseline.value.type : null;
  // svelte-ignore state_referenced_locally
  const title = isNew ? 'Add a Place to Send To' : `${editing ? 'Edit' : 'Replace'} ${baseline?.value.name}’s receiver`;

  let name = $state('');
  // svelte-ignore state_referenced_locally
  let draft = $state<ReceiverDraft>({
    ...emptyReceiver(baseline?.value.type ?? 'email', baseline?.value.type === 'webhook' ? baseline.value.header_names : []),
    ...(baseline?.value.email ? { email: editEmail(baseline.value.email) } : {}),
    ...(baseline?.value.mqtt ? { mqtt: editMqtt(baseline.value.mqtt) } : {}),
  });
  let busy = $state(false);
  let slow = $state(false);
  let tried = $state(false);
  let line = $state<{ tone: 'bad' | 'slow'; text: string } | null>(null);
  /**
   * The channel as it is now, to check before replacing again: `changed` after a 412 or a version the person didn't
   * see; `unclear` when a save's outcome wasn't known and the channel has moved since (perhaps this save, perhaps
   * another device).
   */
  let reviewing = $state<'changed' | 'unclear' | null>(null);

  // This sheet's lifetime: it ends with the sheet, and with the page's.
  // svelte-ignore state_referenced_locally
  const sheet = new Scope(engine.lifetime?.() ?? new Lifetime());
  // svelte-ignore state_referenced_locally
  const sheetEngine: EngineContext = { ...engine, lifetime: () => sheet.lifetime };
  let adding: PutNotificationChannel | null = null;
  // svelte-ignore state_referenced_locally
  const own = baseline ? receiverWriter(client, id, () => current, sheetEngine, baseline) : null;
  $effect(() => { if (own && current) own.writer.observe(current); });

  onDestroy(() => {
    adding = null;
    draft = emptyReceiver('email');
    sheet.end();
  });

  /** The outcome wasn't known: a version the person didn't see is reviewed before anything is sent again. */
  function unclearFound(observed: Item<ChannelValue> | 'gone' | null) {
    if (!observed || observed === 'gone' || !baseline || observed.version === baseline.version) return;
    baseline = { version: observed.version, value: observed.value };
    reviewing = 'unclear';
  }

  const problem = $derived((isNew ? nameProblem(name) : null) ?? receiverProblem(draft, before));
  const cleared = $derived(before ? clearedWords(before, draft) : null);
  const gone = $derived(!isNew && current === null);

  function setKind(type: ChannelType) {
    draft = { ...draft, type };
  }

  async function send() {
    tried = true;
    if (busy || problem || gone || !canWrite()) return;
    busy = true;
    line = null;
    const settings = receiverSettings(draft);
    if (own && baseline) {
      const outcome = await own.replace({ version: baseline.version, value: baseline.value }, draft.type, settings, (step: Progress<ChannelValue>) => {
        if (step.kind === 'saving') slow = true;
        if (step.kind === 'read') unclearFound(step.observed);
      });
      if (outcome.kind === 'stopped') return;
      busy = false;
      slow = false;
      switch (outcome.kind) {
        case 'saved': ondone(outcome.item.version); return;
        case 'review':
        case 'conflict': {
          // Never sent again by itself: the person checks the channel as it is now, then replaces it again or not.
          const now = outcome.current;
          if (now) baseline = { version: now.version, value: now.value };
          reviewing = 'changed';
          return;
        }
        case 'gone': line = { tone: 'slow', text: DELETED_ELSEWHERE }; return;
        case 'refused': line = { tone: 'bad', text: `The server didn’t accept this receiver. ${outcome.message.replace(/\.?$/, '.')}` }; return;
        case 'unclear':
          if (outcome.observed === 'gone') {
            line = { tone: 'slow', text: DELETED_ELSEWHERE };
            return;
          }
          unclearFound(outcome.observed);
          if (!reviewing) line = { tone: 'bad', text: `${UNCONFIRMED} Send a test to check the receiver, or ${editing ? 'save it' : 'replace it'} again.` };
          return;
        default: return;
      }
    }
    adding = { name: name.trim(), type: draft.type, settings };
    const outcome = await create(sheetEngine, {
      target: { key: `notification-channel/${id}`, href: '/settings/notifications', setting: 'New notification channel', name: adding.name },
      put: (signal) => (adding ? client.putNotificationChannel(id, adding, { create: true }, signal) : Promise.resolve(LET_GO)),
      read: (signal) => client.notificationChannel(id, signal),
    });
    adding = null;
    if (outcome.kind === 'stopped') return;
    busy = false;
    switch (outcome.kind) {
      case 'done':
      case 'exists': ondone(null); return;
      case 'refused': line = { tone: 'bad', text: `The server didn’t accept this. ${outcome.message.replace(/\.?$/, '.')}` }; return;
      case 'unclear':
        if (outcome.observed && outcome.observed !== 'gone') ondone(null);
        else line = { tone: 'bad', text: outcome.observed === 'gone' ? `${UNCONFIRMED} It isn’t on the server.` : UNCONFIRMED };
        return;
      default: return;
    }
  }

  function addHeader() {
    draft = { ...draft, headers: [...draft.headers, { name: '', value: '' }] };
  }
  function setHeader(index: number, part: 'name' | 'value', text: string) {
    draft = { ...draft, headers: draft.headers.map((header, i) => (i === index ? { ...header, [part]: text } : header)) };
  }
  function removeHeader(index: number) {
    draft = { ...draft, headers: draft.headers.filter((_, i) => i !== index) };
  }
</script>

<SettingsDialog {title} name={isNew ? 'new-channel' : 'receiver'} onclose={() => { if (!busy) onclose(); }}>
  {#if offline}<SheetOffline />{/if}
  {#if gone}
    <p class="nf-review" role="status">{DELETED_ELSEWHERE}</p>
  {:else if reviewing && before}
    <div class="nf-review" role="status" data-receiver-review={reviewing}>
      {#if editing}
        <p>{reviewing === 'unclear' ? 'Couldn’t confirm the save.' : 'This channel was changed on another device.'} Check its current settings before saving again.</p>
      {:else if reviewing === 'unclear'}
        <p>Couldn’t confirm the receiver was replaced, and the channel has changed since you opened this: by this replacement, or on another device. Check it before replacing it again.</p>
      {:else}
        <p>This channel was changed on another device. Its receiver may have been replaced too. Check it before replacing it again.</p>
      {/if}
      <p class="now" data-receiver-now>Now: “{before.name}”, {channelLine(before)}.</p>
      {#if editing}
        {#each before.email ? emailDetails(before.email) : before.mqtt ? mqttDetails(before.mqtt) : [] as [label, value] (label)}
          <div class="nf-row"><span class="nf-row-text">{label}</span><span class="nf-value">{value}</span></div>
        {/each}
      {/if}
    </div>
  {/if}
  {#if isNew}
    <label class="nf-label" for={`new-channel-name-${id}`}>Name</label>
    <input id={`new-channel-name-${id}`} class="nf-field" data-channel-new-name maxlength="80" placeholder="Phone" autocomplete="off" data-autofocus
      value={name} oninput={(event) => { name = event.currentTarget.value; }} />
  {:else if draft.type !== editing}
    <p class="lead">Enter the whole receiver. Anything left empty is cleared on the server.</p>
  {/if}

  <span class="nf-label" id={`receiver-kind-${id}`}>Kind</span>
  <Segmented name={`receiver-kind-${id}`} labelledby={`receiver-kind-${id}`} data-receiver-kind value={draft.type}
    options={channelKinds(capabilities)} onchange={setKind} />

  {#if draft.type === 'email'}
    <EmailReceiverFields {id} bind:draft={draft.email} saved={before?.email} />
  {:else if draft.type === 'mqtt'}
    <MqttReceiverFields {id} bind:draft={draft.mqtt} saved={before?.mqtt} />
  {:else if draft.type === 'webhook'}
    <label class="nf-label" for={`receiver-url-${id}`}>Address</label>
    <input id={`receiver-url-${id}`} class="nf-field" data-receiver-url type="url" autocomplete="off" spellcheck="false"
      placeholder={isNew ? 'https://…' : 'https://… (the old address isn’t shown)'} value={draft.url}
      oninput={(event) => { draft = { ...draft, url: event.currentTarget.value }; }} />
    <span class="nf-label">Headers</span>
    <div class="nf-group" data-receiver-headers>
      {#each draft.headers as header, index (index)}
        <div class="nf-row header">
          <input class="nf-field" aria-label="Header name" placeholder="Name" autocomplete="off" spellcheck="false" value={header.name}
            data-header-name={index} oninput={(event) => setHeader(index, 'name', event.currentTarget.value)} />
          <input class="nf-field" aria-label={`${header.name || 'Header'} value`} placeholder="Value" type="password" autocomplete="off"
            data-header-value={index} value={header.value} oninput={(event) => setHeader(index, 'value', event.currentTarget.value)} />
          <button type="button" class="nf-link" aria-label={`Remove ${header.name || 'header'}`} onclick={() => removeHeader(index)}>Remove</button>
        </div>
      {/each}
      <div class="nf-row">
        <button type="button" class="nf-link" data-header-add disabled={draft.headers.length >= 16} onclick={addHeader}>Add Header</button>
      </div>
    </div>
    <label class="nf-label" for={`receiver-secret-${id}`}>Signing secret</label>
    <input id={`receiver-secret-${id}`} class="nf-field" data-receiver-secret type="password" autocomplete="off" placeholder="Optional"
      value={draft.signingSecret} oninput={(event) => { draft = { ...draft, signingSecret: event.currentTarget.value }; }} />
    <p class="nf-note">With a signing secret, each request carries X-Signature-256, so the receiver can check it came from this server.</p>
  {:else if draft.type === 'pushover'}
    <label class="nf-label" for={`receiver-app-token-${id}`}>Application token</label>
    <input id={`receiver-app-token-${id}`} class="nf-field" data-receiver-app-token type="password" autocomplete="off" spellcheck="false"
      placeholder={isNew ? 'Application API token' : 'Application API token (the old token isn’t shown)'} value={draft.applicationToken}
      oninput={(event) => { draft = { ...draft, applicationToken: event.currentTarget.value }; }} />
    <label class="nf-label" for={`receiver-user-key-${id}`}>User key</label>
    <input id={`receiver-user-key-${id}`} class="nf-field" data-receiver-user-key type="password" autocomplete="off" spellcheck="false"
      placeholder={isNew ? 'User or group key' : 'User or group key (the old key isn’t shown)'} value={draft.userKey}
      oninput={(event) => { draft = { ...draft, userKey: event.currentTarget.value }; }} />
    <label class="nf-label" for={`receiver-device-${id}`}>Device (optional)</label>
    <input id={`receiver-device-${id}`} class="nf-field" data-receiver-device type="text" maxlength="25" autocomplete="off" spellcheck="false"
      placeholder="All devices" value={draft.device}
      oninput={(event) => { draft = { ...draft, device: event.currentTarget.value }; }} />
    <label class="nf-label" for={`receiver-priority-${id}`}>Priority</label>
    <select id={`receiver-priority-${id}`} class="nf-select" data-receiver-priority value={String(draft.priority)}
      onchange={(event) => { draft = { ...draft, priority: Number(event.currentTarget.value) }; }}>
      {#each PUSHOVER_PRIORITIES as option (option.value)}
        <option value={String(option.value)}>{option.label}</option>
      {/each}
    </select>
    <p class="nf-note" data-pushover-help>Create an application token and copy your user key at <a class="nf-link" href="https://pushover.net" target="_blank" rel="noopener noreferrer">pushover.net</a>.</p>
  {:else}
    <label class="nf-label" for={`receiver-server-${id}`}>Server</label>
    <input id={`receiver-server-${id}`} class="nf-field" data-receiver-server type="url" autocomplete="off" spellcheck="false"
      placeholder={isNew ? 'https://ntfy.sh' : 'https://… (the old server isn’t shown)'} value={draft.server}
      oninput={(event) => { draft = { ...draft, server: event.currentTarget.value }; }} />
    <label class="nf-label" for={`receiver-topic-${id}`}>Topic</label>
    <input id={`receiver-topic-${id}`} class="nf-field" data-receiver-topic type="password" autocomplete="off" spellcheck="false"
      placeholder="Letters, digits, - and _" value={draft.topic} oninput={(event) => { draft = { ...draft, topic: event.currentTarget.value }; }} />
    <p class="nf-note">Anyone who knows the topic on a public server can read it: make it long and hard to guess.</p>
    <label class="nf-label" for={`receiver-token-${id}`}>Token</label>
    <input id={`receiver-token-${id}`} class="nf-field" data-receiver-token type="password" autocomplete="off" placeholder="Optional"
      value={draft.token} oninput={(event) => { draft = { ...draft, token: event.currentTarget.value }; }} />
  {/if}

  {#if !isNew}
    <p class="nf-note warn" data-receiver-warning>{[cleared, 'Notifications still waiting for the old receiver are cancelled.'].filter(Boolean).join(' ')}</p>
  {/if}
  {#if tried && problem}<p class="nf-note bad" data-receiver-problem>{problem}</p>{/if}
  {#if line}<p class="nf-note {line.tone}" role="status" data-receiver-line={line.tone}>{line.text}</p>{/if}
  {#if slow}<p class="nf-note" role="status">{SAVING}</p>{/if}

  <!-- In the order they are seen, which is the order Tab takes: main first on a phone, where they stack. -->
  <div class="nf-buttons" class:nf-stacked={$phone} data-nf-footer>
    {#snippet cancelButton()}<button type="button" class="nf-btn" disabled={busy} data-autofocus={isNew ? undefined : ''} onclick={onclose}>Cancel</button>{/snippet}
    {#snippet sendButton()}
      <button type="button" class="nf-btn nf-main" data-receiver-send disabled={busy || offline || gone} aria-busy={busy} onclick={send}>
        {isNew ? 'Add' : editing ? (reviewing ? 'Save Anyway' : 'Save') : (reviewing ? 'Replace Receiver Anyway' : 'Replace Receiver')}
      </button>
    {/snippet}
    {#if $phone}{@render sendButton()}{@render cancelButton()}{:else}{@render cancelButton()}{@render sendButton()}{/if}
  </div>
</SettingsDialog>

<style>
  .lead {
    margin: 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .header .nf-field {
    flex: 1;
    min-width: 120px;
  }

  .warn {
    color: var(--sw-slow);
  }

  .bad {
    color: #ef7b7b;
  }

  .slow {
    color: var(--sw-slow);
  }

  .now {
    margin: 0;
    color: var(--sw-text-2);
  }
</style>
