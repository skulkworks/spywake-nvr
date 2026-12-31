<!--
  Settings → Notifications:
  - Home and away (`HomeAwayGroup`): the mode now, who may switch, and the last switches.
  - Rules: each with its switch (saves at once), its name, and a line built from what it really matches; a rule opens
    its sheet (`RuleSheet`). New Rule… needs somewhere to send to first.
  - Send to: each channel with its kind, header names, the secrets that are set, Working or Failing from its own latest
    delivery, and Send Test. A failing channel says why under its row and puts the amber dot on the sidebar. A channel
    opens its sheet (`ChannelSheet`): Rename, Replace Receiver… (`ReceiverSheet`), Delete….
  - Recent: the last deliveries with their state, and Show All for the most the server lists at once, kept up to date
    through the same feed while it is open.
  Rules and channels come from the admin mirror and update in place; deliveries from the feed in `notification-data.ts`.
  Every write goes through the save engine (`notification-writes.ts`), one writer per rule and per channel, all in the
  lifetime `NotificationsPage` gives this body: a new sign-in makes a new body.
  Send Test is one invocation at a time: while its outcome isn't known, Check Again (the same key)
  is the row's action; another test needs Send Another Test… and its confirmation, and gets a new key. Once the test is
  too old to ask about, it stays unresolved, and Send Another Test… is the only way on.
-->
<script lang="ts">
  import './notifications.css';
  import { onDestroy, onMount } from 'svelte';
  import { get } from 'svelte/store';
  import type { NotificationDelivery, NotificationRule } from '../../lib/sw/api';
  import { classNamesMap } from '../events/list-model';
  import { useSession } from '../session-context';
  import { formatTime } from '../timeline/timezone';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import { ItemWriter, type Item, type Lifetime } from './engine';
  import { runTest, type UnresolvedTest } from './channel-test';
  import { actionLine, DELETED_ELSEWHERE, outcomeLine, REFUSALS, STILL_RUNNING, UNCONFIRMED, type RowLine as Line } from './lines';
  import { DELIVERIES_ALL, deliveriesFor, mirrorItems } from './notification-data';
  import { channelAdapter, enabledChange, ruleAdapter, type ChannelValue } from './notification-writes';
  import {
    channelLine, channelStatus, deliveryState, failingLine, failureWords, newRule, ruleLine, testKeyUsable, type Names,
  } from './notifications';
  import ChannelSheet from './ChannelSheet.svelte';
  import ReceiverSheet from './ReceiverSheet.svelte';
  import HomeAwayGroup from './HomeAwayGroup.svelte';
  import RowLine from './RowLine.svelte';
  import RuleSheet from './RuleSheet.svelte';
  import type { SectionPageProps } from './pages';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsDialog from '../SettingsDialog.svelte';

  let { section }: SectionPageProps = $props();

  const session = useSession();
  const settings = useSettings();
  const { recorder, zones, catalog, connection, people } = session;
  const rules = mirrorItems(session, 'notification_rule');
  const channels = mirrorItems(session, 'notification_channel');
  const cameraItems = mirrorItems(session, 'camera');
  const deliveries = deliveriesFor(session);
  onMount(() => { deliveries.refresh(); });

  const MAX_RULES = 100;
  const MAX_CHANNELS = 32;
  const RECENT = 5;

  const offline = $derived($connection.down);
  const leftObjectsCapable = $derived($recorder?.info.capabilities.includes('incidents.left_objects') ?? false);
  const serverZone = $derived($recorder?.info.timezone ?? 'UTC');
  const classNames = $derived(classNamesMap($recorder?.info.classes));
  const names: Names = $derived({
    camera: (id) => $cameraItems.get(id)?.value.name ?? null,
    zone: (id) => $zones.get(id)?.name ?? null,
    account: (id) => $people?.users.get(id)?.value.name ?? null,
    channel: (id) => $channels.get(id)?.value.name ?? null,
    className: (code) => classNames.get(code) ?? `class ${code}`,
    serverZone,
  });

  const byName = <T extends { readonly label: string; readonly id: string }>(a: T, b: T) => a.label.localeCompare(b.label) || a.id.localeCompare(b.id);
  /** Every configured camera, in the catalog's order, then any the catalog doesn't show (hidden) by name. */
  const cameraOptions = $derived.by(() => {
    const order = ($catalog ?? []).map((camera) => camera.id);
    const listed = order.filter((id) => $cameraItems.has(id)).map((id) => ({ id, label: $cameraItems.get(id)!.value.name }));
    const rest = [...$cameraItems].filter(([id]) => !order.includes(id)).map(([id, item]) => ({ id, label: item.value.name })).sort(byName);
    return [...listed, ...rest];
  });
  const zoneOptions = $derived([...$zones].map(([id, zone]) => ({ id, label: `${names.camera(zone.camera_id) ?? 'Removed camera'} · ${zone.name}` })).sort(byName));
  const accountOptions = $derived($people
    ? [...$people.users].map(([id, item]) => ({ id, label: item.value.name })).sort(byName) : []);
  const channelOptions = $derived([...$channels].map(([id, item]) => ({ id, label: item.value.name })).sort(byName));
  const hasReceivers = $derived(channelOptions.length > 0 || accountOptions.length > 0);
  const ruleList = $derived([...$rules].map(([id, item]) => ({ id, item, label: item.value.name })).sort(byName));

  // --- Writers: one per item, for this lifetime (a new sign-in or a check of access starts new ones). ---
  const writers = new Map<string, { life: Lifetime | undefined; writer: ItemWriter<NotificationRule> | ItemWriter<ChannelValue> }>();
  function writerFor<T>(key: string, make: () => ItemWriter<T>): ItemWriter<T> {
    const life = settings.engine.lifetime?.();
    const known = writers.get(key);
    if (known && known.life === life) return known.writer as unknown as ItemWriter<T>;
    const writer = make();
    writers.set(key, { life, writer: writer as never });
    return writer;
  }
  const ruleWriter = (id: string) => writerFor<NotificationRule>(`rule:${id}`,
    () => new ItemWriter(ruleAdapter(session.client, id, () => get(rules).get(id) ?? null), settings.engine, get(rules).get(id) ?? null));
  const channelWriter = (id: string) => writerFor<ChannelValue>(`channel:${id}`,
    () => new ItemWriter(channelAdapter(session.client, id, () => get(channels).get(id) ?? null), settings.engine, get(channels).get(id) ?? null));
  // The mirror's items reach the writers made so far; a newer version replaces what each knows (never a baseline).
  $effect(() => {
    for (const [id, item] of $rules) (writers.get(`rule:${id}`)?.writer as ItemWriter<NotificationRule> | undefined)?.observe(item);
    for (const [id, item] of $channels) (writers.get(`channel:${id}`)?.writer as ItemWriter<ChannelValue> | undefined)?.observe(item);
  });

  // --- A rule's switch: saves at once. ---
  let switching = $state<Record<string, boolean>>({});
  let ruleLines = $state<Record<string, Line | null>>({});
  let wantedOn = $state<Record<string, boolean>>({});
  const ENABLE_WORDS = { invalid_value: 'Every camera this rule names was removed. Choose its cameras first.' };

  async function setEnabled(id: string, on: boolean, retry = false) {
    if (!settings.canWrite()) return;
    const writer = ruleWriter(id);
    if (!writer.item) return;
    const baseline = writer.begin();
    switching = { ...switching, [id]: on };
    wantedOn = { ...wantedOn, [id]: on };
    ruleLines = { ...ruleLines, [id]: null };
    const outcome = await writer.save(baseline, { ...enabledChange(on), retry }, (step) => {
      if (step.kind === 'unclear') ruleLines = { ...ruleLines, [id]: { tone: 'bad', text: UNCONFIRMED } };
      if (step.kind === 'read') ruleLines = { ...ruleLines, [id]: outcomeLine({ kind: 'unclear', observed: step.observed }, { say: onOff, shown: baseline.value }) };
    });
    const { [id]: _done, ...rest } = switching;
    switching = rest;
    ruleLines = { ...ruleLines, [id]: outcomeLine(outcome, { say: onOff, shown: (writer.shown ?? baseline).value, words: on ? ENABLE_WORDS : {} }) };
  }
  const onOff = (rule: NotificationRule) => (rule.enabled ? 'on' : 'off');

  // --- Send Test: one invocation at a time, its key kept until its outcome is known. ---
  let testing = $state<Record<string, boolean>>({});
  let testLines = $state<Record<string, Line | null>>({});
  /** A test whose outcome isn't known (`channel-test.ts`): kept until it is, even once it can't be asked about. */
  let unresolved = $state<Record<string, UnresolvedTest | undefined>>({});
  /** The channel Send Another Test… asks about. */
  let another = $state<string | null>(null);
  /** Test sends aren't in Recent, so only the receiving end can say whether it arrived. */
  const CANT_CHECK = 'This test can no longer be checked from here. Look in the receiving app or service to see whether it arrived.';

  /** A new test (`check` false), or Check Again for the one whose outcome isn't known. */
  async function sendTest(id: string, check = false) {
    if (!settings.canWrite() || testing[id]) return;
    const first = unresolved[id] ?? null;
    if (check ? !first : first) return;
    if (first && (first.expired || !testKeyUsable(first.startedMs, Date.now()))) {
      // Too old to ask about: it stays unresolved, so another test still needs Send Another Test… and its confirmation.
      unresolved = { ...unresolved, [id]: { ...first, expired: true } };
      testLines = { ...testLines, [id]: { tone: 'bad', text: CANT_CHECK } };
      return;
    }
    testing = { ...testing, [id]: true };
    testLines = { ...testLines, [id]: null };
    const { outcome, unresolved: open, neverTaken } = await runTest(settings.engine, session.client, id, first);
    if (outcome.kind === 'stopped') return;
    const { [id]: _done, ...rest } = testing;
    testing = rest;
    unresolved = { ...unresolved, [id]: open ?? undefined };
    let line: Line | null;
    if (outcome.kind === 'done') {
      const result = outcome.value;
      line = result.delivered
        ? { tone: 'info', text: `Test sent.${result.status ? ` The receiver answered ${result.status}.` : ''}` }
        : { tone: 'bad', text: `The test didn’t arrive. ${failureWords(result.error, result.status)}` };
      deliveries.refresh(true);
    } else if (outcome.kind === 'pending') {
      line = { tone: 'slow', text: STILL_RUNNING };
    } else if (outcome.kind === 'unclear') {
      line = neverTaken
        ? { tone: 'bad', text: 'Notifications aren’t being sent right now, so the test wasn’t either. Try again in a moment.' }
        : { tone: 'bad', text: 'Couldn’t confirm the test.' };
    } else {
      line = actionLine(outcome, () => '');
    }
    testLines = { ...testLines, [id]: line };
  }

  /** Send Another Test…, confirmed: the first test's key is let go and a new test gets its own. */
  function sendAnother() {
    const id = another;
    another = null;
    if (!id) return;
    unresolved = { ...unresolved, [id]: undefined };
    void sendTest(id);
  }

  // --- Sheets ---
  let ruleOpen = $state<{ readonly id: string; readonly isNew: boolean } | null>(null);
  let channelOpen = $state<string | null>(null);
  let receiverOpen = $state<{ readonly id: string; readonly isNew: boolean } | null>(null);
  type Deleting = {
    readonly kind: 'rule' | 'channel'; readonly id: string; readonly name: string; readonly baseline: Item<NotificationRule> | Item<ChannelValue>;
    /** Which opening of a delete confirmation this is: a fresh confirmation after a 412 keeps it, Cancel ends it. */
    readonly opened: number;
    /** Deleted on another device: the sheet says so, and only closes. */
    readonly gone?: boolean;
  };
  let deleting = $state<Deleting | null>(null);
  let openings = 0;
  /** The openings whose delete is out: each confirmation is busy only with its own. */
  let deletesOut = $state<Record<number, boolean>>({});
  let deleteLine = $state<string | null>(null);
  /** What a delete ended with once its confirmation had gone: shown under the item's row. */
  let deleteRowLines = $state<Record<string, Line | null>>({});

  function openDelete(kind: Deleting['kind'], id: string, name: string, baseline: Deleting['baseline']) {
    deleteLine = null;
    deleteRowLines = { ...deleteRowLines, [id]: null };
    deleting = { kind, id, name, baseline, opened: ++openings };
  }

  const newId = () => crypto.randomUUID();
  function openNewRule() {
    if (!settings.canWrite() || !hasReceivers) return;
    ruleOpen = { id: newId(), isNew: true };
  }
  function openNewChannel() {
    if (!settings.canWrite()) return;
    receiverOpen = { id: newId(), isNew: true };
  }

  /** The rules that send to a channel, by name. */
  const rulesSendingTo = (channel: string) => ruleList.filter((rule) => rule.item.value.channel_ids.includes(channel)).map((rule) => rule.label);

  /**
   * Deletes what the open confirmation is for. Its answer goes only where it came from: to that same
   * confirmation while it is still open, otherwise to the item's row, never to a confirmation opened since.
   */
  async function confirmDelete() {
    const target = deleting;
    if (!target || target.gone || deletesOut[target.opened] || !settings.canWrite()) return;
    deletesOut = { ...deletesOut, [target.opened]: true };
    deleteLine = null;
    const outcome = target.kind === 'rule'
      ? await ruleWriter(target.id).remove(target.baseline as Item<NotificationRule>)
      : await channelWriter(target.id).remove(target.baseline as Item<ChannelValue>);
    const { [target.opened]: _done, ...out } = deletesOut;
    deletesOut = out;
    const here = deleting?.opened === target.opened;
    /** Says `text` in the confirmation that sent it when it is still open, otherwise under the item's row. */
    const say = (text: string) => {
      if (here) deleteLine = text;
      else deleteRowLines = { ...deleteRowLines, [target.id]: { tone: 'bad', text } };
    };
    switch (outcome.kind) {
      case 'deleted':
        if (here) deleting = null;
        return;
      case 'gone':
        if (here) {
          deleting = { ...target, gone: true };
          deleteLine = DELETED_ELSEWHERE;
        }
        return;
      case 'conflict':
        if (!here) {
          say('It was changed on another device, so it wasn’t deleted.');
        } else if (outcome.current) {
          // A fresh confirmation: the item as it is now, deleted only against its current version.
          deleting = { ...target, name: (outcome.current.value as { name: string }).name, baseline: outcome.current };
          deleteLine = 'It was changed on another device, so it wasn’t deleted. This is it now: delete it if you still want to.';
        } else {
          deleteLine = 'It was changed on another device, so it wasn’t deleted, and it couldn’t be read again. Close this and try again.';
        }
        return;
      case 'refused': {
        if (outcome.code === 'in_use') {
          const using = rulesSendingTo(target.id);
          say(using.length
            ? `${using.join(', ')} ${using.length === 1 ? 'sends' : 'send'} here. Send ${using.length === 1 ? 'it' : 'them'} somewhere else or delete ${using.length === 1 ? 'it' : 'them'} first.`
            : 'A rule sends here. Send it somewhere else or delete it first.');
        } else {
          say(REFUSALS[outcome.code] ?? `The server didn’t delete it. ${outcome.message.replace(/\.?$/, '.')}`);
        }
        return;
      }
      case 'unclear':
        if (outcome.observed === 'gone') {
          if (here) deleting = null;
        } else {
          say(`${UNCONFIRMED}${outcome.observed ? ' It’s still on the server.' : ''}`);
        }
        return;
      default:
        return;
    }
  }

  // --- Recent: Show All reads the most the server lists through the feed while it is open. ---
  let showAll = $state(false);
  /** This opening of Show All: how to let go, and which opening it is, so only its own answer is shown expanded. */
  let letGo = $state.raw<ReturnType<typeof deliveries.showAll> | null>(null);
  function toggleAll() {
    showAll = !showAll;
    letGo?.();
    letGo = showAll ? deliveries.showAll() : null;
  }
  onDestroy(() => { letGo?.(); });
  /**
   * Every delivery Show All read, once this opening's own read has come back; the newest few until then, when that read
   * fails (with the failure line) and when it is closed.
   */
  const wide = $derived(showAll && letGo !== null && $deliveries.recentOpening === letGo.opening);
  const recent = $derived(wide ? ($deliveries.recent ?? []) : ($deliveries.recent ?? []).slice(0, RECENT));
  const statusOf = (id: string) => ($deliveries.allowed && $deliveries.byChannel
    ? channelStatus($deliveries.byChannel.get(id) ?? [], id, $deliveries.since.get(id) ?? null) : null);

  const dayFormat = $derived(new Intl.DateTimeFormat(undefined, { weekday: 'short', day: 'numeric', month: 'short', timeZone: serverZone }));
  function when(us: number): string {
    const at = new Date(us / 1000);
    const today = dayFormat.format(new Date(session.serverNowUs() / 1000));
    const day = dayFormat.format(at);
    const time = formatTime(us, serverZone);
    return day === today ? time : `${day}, ${time}`;
  }
  function deliveryTitle(delivery: NotificationDelivery): string {
    const rule = $rules.get(delivery.rule_id)?.value.name ?? 'A deleted rule';
    return delivery.phase === 'end' ? `${rule}, ended` : rule;
  }
</script>

<SectionPage {section} description="Rules choose which events notify. Each rule sends to a phone app or another service.">
  <HomeAwayGroup />

  <div data-settings-row="rules">
    <SettingsGroup title="Rules" name="rules">
      {#snippet action()}
        <button type="button" class="nf-link" data-rule-new disabled={!hasReceivers || ruleList.length >= MAX_RULES} onclick={openNewRule}>New Rule…</button>
      {/snippet}
      {#each ruleList as rule (rule.id)}
        {@const on = switching[rule.id] ?? rule.item.value.enabled}
        <div class="item" class:off={!on} data-rule={rule.id}>
          <label class="nf-switch-hit">
            <input type="checkbox" role="switch" class="nf-switch" aria-label={`${rule.label}: on`} checked={on} data-rule-switch
              onchange={(event) => { void setEnabled(rule.id, event.currentTarget.checked); }} />
          </label>
          <button type="button" class="open" data-rule-open onclick={() => { ruleOpen = { id: rule.id, isNew: false }; }}>
            <span class="title">{rule.label}</span>
            <span class="help" data-rule-line>{ruleLine(rule.item.value, names)}</span>
          </button>
          <svg class="chevron" viewBox="0 0 20 20" aria-hidden="true"><path d="M8 5l5 5-5 5" /></svg>
          {#if ruleLines[rule.id]}
            {@const line = ruleLines[rule.id]!}
            <div class="line"><RowLine {line} onaction={(kind) => { if (kind === 'change-to' || kind === 'try-again') void setEnabled(rule.id, wantedOn[rule.id] ?? !on, true); }} /></div>
          {/if}
          {#if deleteRowLines[rule.id]}
            {@const line = deleteRowLines[rule.id]!}
            <div class="line" data-delete-row-line><RowLine {line} /></div>
          {/if}
        </div>
      {:else}
        <p class="empty" data-rules-empty>
          {hasReceivers ? 'No rules yet. A rule chooses which events notify, and where they go.' : 'No rules yet. Add a place to send to first, then a rule for what to send there.'}
        </p>
      {/each}
    </SettingsGroup>
  </div>

  <div data-settings-row="send-to">
    <SettingsGroup title="Send to" name="channels">
      {#snippet action()}
        <button type="button" class="nf-link" data-channel-new disabled={channelOptions.length >= MAX_CHANNELS} onclick={openNewChannel}>Add…</button>
      {/snippet}
      {#each channelOptions as option, index (option.id)}
        {@const channel = $channels.get(option.id)!}
        {@const status = statusOf(option.id)}
        {@const pending = unresolved[option.id]}
        <div class="item" data-channel={option.id} data-channel-status={status?.state ?? 'none'} data-settings-row={index === 0 ? 'send-test' : undefined}>
          <button type="button" class="open" data-channel-open onclick={() => { channelOpen = option.id; }}>
            <span class="title">{option.label}</span>
            <span class="help">{channelLine(channel.value)}</span>
          </button>
          <span class="tail">
            {#if status?.state === 'changed'}
              <span class="nf-state quiet" data-status>No notifications since the change</span>
            {:else if status}
              <span class="nf-state" class:nf-good={status.state === 'working'} class:nf-bad={status.state === 'failing'} data-status>{status.state === 'working' ? 'Working' : 'Failing'}</span>
            {:else if $deliveries.byChannel}
              <span class="nf-state quiet" data-status>No recent notifications</span>
            {/if}
            {#if pending?.expired}
              <!-- Can't be asked about any more: only Send Another Test… below, with its confirmation. -->
            {:else if pending}
              <button type="button" class="nf-btn nf-small" data-channel-check disabled={testing[option.id] || offline} aria-busy={testing[option.id] ?? false}
                aria-label={`Check Again: ${option.label}’s test`} onclick={() => { void sendTest(option.id, true); }}>{testing[option.id] ? 'Checking…' : 'Check Again'}</button>
            {:else}
              <button type="button" class="nf-btn nf-small" data-channel-test disabled={testing[option.id] || offline} aria-busy={testing[option.id] ?? false}
                aria-label={`Send Test to ${option.label}`} onclick={() => { void sendTest(option.id); }}>{testing[option.id] ? 'Sending…' : 'Send Test'}</button>
            {/if}
            <svg class="chevron" viewBox="0 0 20 20" aria-hidden="true"><path d="M8 5l5 5-5 5" /></svg>
          </span>
          {#if status && status.state === 'failing'}
            <div class="line"><RowLine line={{ tone: 'bad', text: failingLine(status.delivery) }} /></div>
          {/if}
          {#if deleteRowLines[option.id]}
            {@const line = deleteRowLines[option.id]!}
            <div class="line" data-delete-row-line><RowLine {line} /></div>
          {/if}
          {#if testLines[option.id]}
            {@const line = testLines[option.id]!}
            <div class="line" data-test-line><RowLine {line} /></div>
          {/if}
          {#if pending && !testing[option.id]}
            <div class="line"><button type="button" class="nf-link" data-channel-test-another onclick={() => { another = option.id; }}>Send Another Test…</button></div>
          {/if}
        </div>
      {:else}
        <p class="empty" data-channels-empty>Nowhere to send to yet. Add email, Pushover, ntfy, a webhook or MQTT.</p>
      {/each}
    </SettingsGroup>
  </div>

  <div data-settings-row="recent">
    <SettingsGroup title="Recent" name="recent" footnote={`The server keeps the last 1,000 notifications of the past 7 days.${showAll ? ` This lists the newest ${DELIVERIES_ALL}.` : ''}`}>
      {#snippet action()}
        <button type="button" class="nf-link" data-recent-all aria-expanded={showAll} onclick={toggleAll}>{showAll ? 'Show Fewer' : 'Show All'}</button>
      {/snippet}
      {#each recent as delivery (delivery.sequence)}
        {@const state = deliveryState(delivery)}
        <div class="item" data-delivery={delivery.sequence}>
          <span class="text">
            <span class="title">{deliveryTitle(delivery)}</span>
            <span class="help">{when(delivery.created_us)} · {$channels.get(delivery.channel_id)?.value.name ?? 'A deleted place'}</span>
          </span>
          <span class="nf-state" class:nf-good={state.tone === 'good'} class:nf-bad={state.tone === 'bad'} class:nf-slow={state.tone === 'slow'} data-delivery-state>{state.text}</span>
        </div>
      {:else}
        <p class="empty" data-recent-empty>
          {#if $deliveries.recent === null && $deliveries.failed}Recent notifications couldn’t be read.{:else if $deliveries.recent === null}Reading…{:else}No notifications in the past 7 days.{/if}
        </p>
      {/each}
      {#if showAll && !wide && $deliveries.failed}<p class="empty" data-recent-all-failed>The full list couldn’t be read; these are the newest.</p>{/if}
    </SettingsGroup>
  </div>
</SectionPage>

{#if ruleOpen}
  <!-- `open` and `id` follow the state they come from: a handler that clears it reads them first. -->
  {@const open = ruleOpen}
  <RuleSheet id={open.id} writer={open.isNew ? null : ruleWriter(open.id)} initial={newRule(channelOptions[0]?.id ?? '')}
    current={open.isNew ? null : ($rules.get(open.id) ?? null)} {names} cameras={cameraOptions} zones={zoneOptions} channels={channelOptions} accounts={accountOptions}
    {leftObjectsCapable} engine={settings.engine} client={session.client} {offline} canWrite={settings.canWrite}
    onclose={() => { ruleOpen = null; }} onsaved={() => { ruleOpen = null; }}
    ondelete={(baseline) => { const id = open.id; ruleOpen = null; openDelete('rule', id, baseline.value.name, baseline); }} />
{/if}

{#if channelOpen}
  {@const id = channelOpen}
  <ChannelSheet {id} writer={channelWriter(id)} current={$channels.get(id) ?? null} {offline} canWrite={settings.canWrite}
    onclose={() => { channelOpen = null; }}
    onreplace={() => { const channel = id; channelOpen = null; receiverOpen = { id: channel, isNew: false }; }}
    ondelete={(baseline) => { const channel = id; channelOpen = null; openDelete('channel', channel, baseline.value.name, baseline); }} />
{/if}

{#if receiverOpen}
  {@const open = receiverOpen}
  <ReceiverSheet id={open.id} writer={open.isNew ? null : channelWriter(open.id)} current={open.isNew ? null : ($channels.get(open.id) ?? null)}
    capabilities={$recorder?.info.capabilities ?? []}
    engine={settings.engine} client={session.client} {offline} canWrite={settings.canWrite}
    onclose={() => { receiverOpen = null; }}
    ondone={(version) => { const id = open.id; const replaced = !open.isNew; receiverOpen = null; if (replaced && version !== null) deliveries.receiverReplaced(id, version); deliveries.refresh(true); }} />
{/if}

{#if deleting}
  {@const target = deleting}
  {#if target.gone}
    <SettingsDialog title={`Delete “${target.name}”?`} name={target.kind === 'rule' ? 'delete-rule' : 'delete-channel'} onclose={() => { deleting = null; }}>
      <p class="nf-review" role="status" data-delete-line>{DELETED_ELSEWHERE}</p>
      <div class="nf-buttons" data-sheet-buttons>
        <button type="button" class="nf-btn nf-main" data-autofocus data-delete-close onclick={() => { deleting = null; }}>Close</button>
      </div>
    </SettingsDialog>
  {:else}
    <!-- A new version of the item is a new confirmation, with that version's ETag. -->
    {#key target.baseline.version}
      <ConfirmSheet name={target.kind === 'rule' ? 'delete-rule' : 'delete-channel'} title={`Delete “${target.name}”?`}
        confirm={target.kind === 'rule' ? 'Delete Rule' : 'Delete'} danger busy={deletesOut[target.opened] ?? false}
        onconfirm={() => { void confirmDelete(); }} oncancel={() => { deleting = null; }}>
        {#if offline}<p><b>Can’t reach the server.</b> Settings can’t be changed until it answers.</p>{/if}
        {#if target.kind === 'rule'}
          <p>Its notifications stop. What it already sent stays in Recent.</p>
        {:else}
          {@const using = rulesSendingTo(target.id)}
          {#if using.length}<p>{using.join(', ')} {using.length === 1 ? 'sends' : 'send'} here: send {using.length === 1 ? 'it' : 'them'} somewhere else first, or the server keeps this place.</p>{/if}
          <p>Notifications waiting to go there are cancelled.</p>
        {/if}
        {#if deleteLine}<p class="bad" role="status" data-delete-line>{deleteLine}</p>{/if}
      </ConfirmSheet>
    {/key}
  {/if}
{/if}

{#if another}
  {@const id = another}
  <ConfirmSheet name="send-another" title="Send another test?" confirm="Send Another Test"
    onconfirm={sendAnother} oncancel={() => { another = null; }}>
    <p>The first test’s outcome isn’t known yet, and it may still arrive. Another test sends a second notification to {$channels.get(id)?.value.name ?? 'this place'}.</p>
  </ConfirmSheet>
{/if}

<style>
  .item {
    position: relative;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--sw-3) var(--sw-5);
    min-height: 52px;
    padding: 8px var(--sw-6);
  }

  .item + .item {
    border-top: 1px solid var(--sw-hairline);
  }

  .open {
    flex: 1;
    min-width: 0;
    display: block;
    padding: 2px 0;
    border: 0;
    background: none;
    color: var(--sw-text);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  /* The whole row opens the sheet; the switch and Send Test sit above. */
  .open::after {
    content: "";
    position: absolute;
    inset: 0;
  }

  .item:has(.open:is(:hover, :focus-visible)) {
    background: var(--sw-lift);
  }

  .open:is(:hover, :focus-visible) {
    background: none;
  }

  .item :global(.nf-switch-hit),
  .tail,
  .line {
    position: relative;
    z-index: 1;
  }

  .title,
  .help {
    display: block;
  }

  .title {
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .help {
    margin-top: 2px;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .off .title,
  .off .help {
    color: var(--sw-text-3);
  }

  .text {
    flex: 1;
    min-width: 0;
  }

  .tail {
    display: flex;
    align-items: center;
    gap: var(--sw-4);
  }

  .quiet {
    color: var(--sw-text-3);
  }

  .quiet::before {
    display: none;
  }

  .chevron {
    width: 16px;
    height: 16px;
    flex: none;
    fill: none;
    stroke: var(--sw-text-3);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .line {
    flex-basis: 100%;
    margin-top: -6px;
  }

  .empty {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .bad {
    color: #ef7b7b;
  }

  @media (max-width: 699px) {
    .item {
      padding: 10px 14px;
    }

    .tail {
      margin-left: auto;
    }
  }
</style>
