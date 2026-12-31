<!--
  The rule sheet: Name; Events (people,
  vehicles or animals with class chips, plain motion, any event); Cameras and Zones; When (also when
  home, and whether the rule works now; only at certain times, with days and one from–to time in the server's time zone); To; Also notify when the event ends; At most once every; Delete Rule…, Cancel, Save.
  Nothing is lost: what the sheet can't express is shown read-only as custom and kept exactly when the rest is saved;
  Replace… opens the sheet's own control for it and writes that instead.
  A form: the draft lives in this sheet only; Save sends the whole rule built from what the person saw, with
  If-Match; a change on another device while it is open, or a 412 on Save, is reviewed field by field.
  Try on Yesterday (analysis.trials.v1), above the buttons, says how many alerts the rule would have sent on a day that
  has been (`TryDay`), and is asked again as the rule is changed.
-->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import type { NotificationRule } from '../../lib/sw/api';
  import { create, FormDraft, type EngineContext, type Item, type ItemWriter, type Outcome } from './engine';
  import { CHANGED_WHILE_EDITING, DELETED_ELSEWHERE, REFUSALS, SAVING, UNCONFIRMED } from './lines';
  import {
    appleWords, atOf, CLASS_CHOICES, camerasWords, channelsWords, COOLDOWNS, cooldownCustom, DAY_LABELS, DAYS, durationWords,
    eventsOf, eventsWords, nameProblem, replacementEvents, ruleReviewRows, scheduleOf, scheduleWords, sendsEnd, withEvents,
    zonesWords, type Names, type Times,
  } from './notifications';
  import { RULE_FIELDS, ruleField } from './notification-writes';
  import PickList from './PickList.svelte';
  import Segmented from './Segmented.svelte';
  import TimeField, { notATime, typedOther, type Typed } from './TimeField.svelte';
  import { minuteText, parseMinute } from '../time-format';
  import { useSettings } from './context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import SheetOffline from './SheetOffline.svelte';
  import type { Control } from '../../lib/sw/control';
  import { sameValue } from './engine';
  import { NEEDS_PLUS, needsPlus, plusAccess } from './plus';
  import { useSession } from '../session-context';
  import { ALSO_WHEN_HOME, ALSO_WHEN_HOME_HELP, alsoWhenHome, bothWords, ONLY_WHEN_HOME, ruleNowWords, ruleWhen } from '../house-mode';
  import { DayTrials, trialServer, TRIALS_CAPABILITY, yesterdayOf, type Opened, type TryState } from './try-day';
  import TryDay from './TryDay.svelte';
  import TryEvent from './TryEvent.svelte';

  let { id, writer, initial, current, names, cameras, zones, channels, accounts, leftObjectsCapable = false, engine, client, offline, canWrite, onclose, ondelete, onsaved }: {
    /** The rule's ID: its item's, or the new one's. */
    id: string;
    /** The rule's writer; null for a new rule. */
    writer: ItemWriter<NotificationRule> | null;
    /** A new rule's starting value. */
    initial: NotificationRule;
    /** The rule as the mirror has it now: null when it is gone (or new). */
    current: Item<NotificationRule> | null;
    names: Names;
    cameras: readonly { readonly id: string; readonly label: string }[];
    zones: readonly { readonly id: string; readonly label: string }[];
    channels: readonly { readonly id: string; readonly label: string }[];
    accounts: readonly { readonly id: string; readonly label: string }[];
    /** Whether the server advertises `incidents.left_objects`. */
    leftObjectsCapable?: boolean;
    engine: EngineContext;
    client: Control;
    offline: boolean;
    canWrite: () => boolean;
    onclose: () => void;
    ondelete: (baseline: Item<NotificationRule>) => void;
    onsaved: () => void;
  } = $props();

  const { phone } = useSettings();
  const fields = ruleField;
  const set = (value: NotificationRule, key: string, field: unknown) => ({ ...value, [key]: field }) as NotificationRule;
  // The draft starts from what the person sees as the sheet opens, and is never moved by a change elsewhere.
  // svelte-ignore state_referenced_locally
  const draft = new FormDraft<NotificationRule>(writer ? writer.begin() : { version: 0, value: initial }, RULE_FIELDS, fields, set);
  // svelte-ignore state_referenced_locally
  const isNew = writer === null;
  let value = $state.raw(draft.draft);
  let baseVersion = $state(draft.baseline.version);
  const title = isNew ? 'New Rule' : draft.baseline.value.name;

  function edit(key: keyof NotificationRule, field: unknown) {
    draft.edit(key, field);
    value = draft.draft;
  }

  // --- When: the mode it works in, and whether it works now. ---
  const session = useSession();
  const { recorder, mode } = session;
  const when = $derived(ruleWhen(value));
  let now = $state(session.serverNowUs());
  $effect(() => {
    void $mode;
    now = session.serverNowUs();
    const timer = setInterval(() => { now = session.serverNowUs(); }, 10_000);
    return () => clearInterval(timer);
  });

  // --- At: kept here as days and times, written to the rule whenever they make a schedule. ---
  let atKind = $state<'any' | 'times' | 'custom'>('any');
  let times = $state<Times>({ days: [...DAYS], start: 22 * 60, end: 6 * 60 });
  /** What is typed in each time field and not taken: still being typed, or not a time. */
  let typed = $state.raw<{ start: Typed | null; end: Typed | null }>({ start: null, end: null });
  function readAt() {
    typed = { start: null, end: null };
    const at = atOf(value.schedule, names.serverZone);
    atKind = at.kind;
    if (at.kind === 'times') times = { days: at.days, start: at.start, end: at.end };
  }
  readAt();

  function setAtKind(kind: 'any' | 'times') {
    typed = { start: null, end: null };
    atKind = kind;
    edit('schedule', kind === 'any' ? null : times.days.length ? scheduleOf({ kind: 'times', ...times }, names.serverZone) : value.schedule);
  }
  function setTimes(next: Times) {
    times = next;
    if (next.days.length) edit('schedule', scheduleOf({ kind: 'times', ...next }, names.serverZone));
  }
  /** Replace… for a custom schedule: the sheet's own control, starting from the first interval's times. */
  function replaceSchedule() {
    const first = value.schedule?.intervals[0];
    times = { days: [...DAYS], start: first?.start_minute ?? 22 * 60, end: first ? first.end_minute % 1440 : 6 * 60 };
    setAtKind('times');
  }

  // --- Events ---
  const events = $derived(eventsOf(value));
  function setEvents(next: Parameters<typeof withEvents>[1]) {
    const written = withEvents(value, next);
    edit('kinds', written.kinds);
    edit('classes', written.classes);
  }
  function toggleClass(code: number) {
    if (events.kind !== 'objects') return;
    const classes = events.classes.includes(code) ? events.classes.filter((each) => each !== code) : [...events.classes, code];
    setEvents({ kind: 'objects', classes });
  }

  /** One switch for the whole rule: its channels, and its Apple devices when it has any. */
  function setEnds(on: boolean) {
    edit('send_end', on);
    if (value.apple_devices?.account_ids.length) edit('apple_devices', { ...value.apple_devices, send_end: on });
  }

  // --- Cooldown: Replace… takes the longest choice not longer than the custom value. ---
  function replaceCooldown() {
    const fitting = COOLDOWNS.filter((choice) => choice.us <= value.cooldown_us).at(-1) ?? COOLDOWNS[0];
    edit('cooldown_us', fitting.us);
  }

  // --- Checks, review and saving ---
  const timeProblem = $derived(atKind === 'times' ? notATime(typed.start) ?? notATime(typed.end) : null);
  /** A time typed and not taken yet is a change too, so closing the sheet asks first. */
  const typing = $derived(atKind === 'times' && (typedOther(typed.start, times.start) || typedOther(typed.end, times.end)));
  const problem = $derived(timeProblem ?? nameProblem(value.name) ?? (atKind === 'times' && !times.days.length ? 'Choose at least one day.' : null)
    ?? ((value.apple_devices?.account_ids.length ?? 0) > 64 ? 'Choose up to 64 people.' : null)
    ?? ((value.channel_ids.length || value.apple_devices?.account_ids.length)
      && value.channel_ids.every((id) => channels.some((channel) => channel.id === id)) ? null : 'Choose where it goes.'));
  const gone = $derived(!isNew && current === null);
  /** The public fields changed on another device since the sheet opened. */
  const elsewhere = $derived(!isNew && current && current.version !== baseVersion ? draft.changedElsewhere(current) : []);
  let reviewing = $state<Item<NotificationRule> | null>(null);
  let choices = $state<Record<string, 'theirs' | 'yours'>>({});
  let busy = $state(false);
  let slow = $state(false);
  let line = $state<{ tone: 'bad' | 'slow'; text: string } | null>(null);
  let leaving = $state(false);

  /** The review's rows: fields that only mean something together are decided together. */
  const rows = $derived(reviewing ? ruleReviewRows(draft.review(reviewing).map((row) => row.key), reviewing.value, value, names) : []);
  function review(item: Item<NotificationRule>) {
    reviewing = item;
    choices = Object.fromEntries(ruleReviewRows(draft.review(item).map((row) => row.key), item.value, value, names).map((row) => [row.key, 'theirs']));
    line = null;
  }
  function useChoices() {
    if (!reviewing) return;
    // Each row's choice goes to every field it covers, so a field is never taken from one admin and its partner from the other.
    const perField: Record<string, 'theirs' | 'yours'> = {};
    for (const row of rows) for (const key of row.keys) perField[key] = choices[row.key] ?? 'theirs';
    draft.resolve(reviewing, perField);
    value = draft.draft;
    baseVersion = draft.baseline.version;
    reviewing = null;
    readAt();
  }

  /** Whether the server's rule holds what the sheet sent, in every field the sheet edits. */
  const sameRule = (a: NotificationRule, b: NotificationRule) => RULE_FIELDS.every((key) => sameValue(fields(a, key), fields(b, key)));

  function refused(code: string, message: string): string {
    return REFUSALS[code] ?? `The server didn’t accept this rule. ${message.replace(/\.?$/, '.')}`;
  }

  /** Takes what is typed in the time fields, as leaving them does: Save may be pressed without that (VoiceOver). */
  function takeTyped() {
    if (atKind !== 'times') return;
    const taken = (held: Typed | null, minute: number) => (held ? parseMinute(held.text) : minute);
    const start = taken(typed.start, times.start);
    const end = taken(typed.end, times.end);
    if (start === null || end === null) {
      typed = { start: typed.start && { ...typed.start, left: true }, end: typed.end && { ...typed.end, left: true } };
      return;
    }
    if (typing) setTimes({ ...times, start, end });
    typed = { start: null, end: null };
  }

  async function save() {
    if (busy || gone || !canWrite()) return;
    takeTyped();
    if (problem) return;
    if (!isNew && !draft.dirty) {
      onclose();
      return;
    }
    busy = true;
    line = null;
    slow = false;
    const wanted = { ...value, name: value.name.trim() };
    if (writer) {
      if (wanted.name !== value.name) edit('name', wanted.name);
      const outcome: Outcome<NotificationRule> = await writer.save(draft.baseline, draft.change(), (step) => {
        if (step.kind === 'saving') slow = true;
        if (step.kind === 'unclear') line = { tone: 'bad', text: UNCONFIRMED };
      });
      busy = false;
      slow = false;
      switch (outcome.kind) {
        case 'saved': onsaved(); return;
        case 'review': review(outcome.current); return;
        case 'conflict':
          if (outcome.current) review(outcome.current);
          else line = { tone: 'slow', text: CHANGED_WHILE_EDITING };
          return;
        case 'gone': line = { tone: 'slow', text: DELETED_ELSEWHERE }; return;
        case 'refused': line = { tone: 'bad', text: refused(outcome.code, outcome.message) }; return;
        case 'unclear':
          if (outcome.observed !== null && outcome.observed !== 'gone' && sameRule(outcome.observed.value, wanted)) {
            onsaved();
            return;
          }
          line = { tone: 'bad', text: outcome.observed === 'gone' ? `${UNCONFIRMED} It isn’t on the server now.` : `${UNCONFIRMED} The server now has a different rule; check it before saving again.` };
          return;
        default: return;
      }
    }
    const outcome = await create(engine, {
      target: { key: `notification-rule/${id}`, href: '/settings/notifications', setting: 'New notification rule', name: wanted.name },
      confirms: (item: NotificationRule) => sameRule(item, wanted),
      put: (signal) => client.putNotificationRule(id, wanted, { create: true }, signal),
      read: (signal) => client.notificationRule(id, signal),
    });
    busy = false;
    switch (outcome.kind) {
      case 'done':
      case 'exists': onsaved(); return;
      case 'refused': line = { tone: 'bad', text: refused(outcome.code, outcome.message) }; return;
      case 'unclear':
        if (outcome.observed && outcome.observed !== 'gone') onsaved();
        else line = { tone: 'bad', text: outcome.observed === 'gone' ? `${UNCONFIRMED} It isn’t on the server.` : UNCONFIRMED };
        return;
      default: return;
    }
  }

  function cancel() {
    if (busy) return;
    if ((draft.dirty || typing) && !leaving) {
      leaving = true;
      return;
    }
    onclose();
  }

  const zoneNames = $derived(zones);

  // --- Trying it on a day that has been. Its name and where it goes change nothing about which alerts it sends. ---
  const canTry = $derived($recorder?.info.capabilities.includes(TRIALS_CAPABILITY) ?? false);
  const yesterday = yesterdayOf(session.serverNowUs(), untrack(() => names.serverZone));
  let trying = $state(false);
  let day = $state(yesterday);
  let tried = $state.raw<TryState>({ kind: 'off' });
  let opened = $state.raw<Opened | null>(null);
  const trials = new DayTrials(trialServer(session.client), (next) => { tried = next; });
  onDestroy(() => trials.stop());
  const noTimes = $derived(atKind === 'times' && (!times.days.length || !!timeProblem));
  $effect(() => {
    if (!trying || noTimes || gone) return;
    const { apple_devices: _, ...rest } = value;
    const change = { rule: { id: isNew ? null : id, value: { ...rest, name: '', enabled: true, channel_ids: [] } } };
    const [when, basis] = [day, current?.version ?? null];
    untrack(() => trials.ask(when, change, basis));
  });
  function hideTry() {
    trying = false;
    trials.stop();
  }
</script>

<SettingsDialog {title} name="rule" onclose={cancel}>
  {#if offline}<SheetOffline />{/if}
  {#if gone}
    <p class="nf-review" role="status" data-rule-gone>{DELETED_ELSEWHERE}</p>
  {:else if reviewing}
    <div class="nf-review" data-rule-review>
      <p>{CHANGED_WHILE_EDITING} Choose what to keep for each:</p>
      {#each rows as row (row.key)}
        <fieldset class="choice" data-review-field={row.key}>
          <legend>{row.title}</legend>
          <!-- One Tab stop per choice: the picked side, or Theirs; the arrow keys move between them. -->
          <label><input type="radio" name={`review-${row.key}`} tabindex={choices[row.key] === 'yours' ? -1 : 0} checked={choices[row.key] === 'theirs'} onchange={() => { choices = { ...choices, [row.key]: 'theirs' }; }} /> Theirs: <span data-review-theirs>{row.theirs}</span></label>
          <label><input type="radio" name={`review-${row.key}`} tabindex={choices[row.key] === 'yours' ? 0 : -1} checked={choices[row.key] === 'yours'} onchange={() => { choices = { ...choices, [row.key]: 'yours' }; }} /> Yours: <span data-review-yours>{row.yours}</span></label>
        </fieldset>
      {/each}
      <button type="button" class="nf-btn nf-small" data-review-use onclick={useChoices}>Use These</button>
    </div>
  {:else if elsewhere.length && current}
    <p class="nf-review" role="status" data-rule-elsewhere>
      {CHANGED_WHILE_EDITING}
      <button type="button" class="nf-link" data-review-open onclick={() => { if (current) review(current); }}>Review Changes</button>
    </p>
  {/if}

  <label class="nf-label" for={`rule-name-${id}`}>Name</label>
  <input id={`rule-name-${id}`} class="nf-field" data-rule-name maxlength="80" value={value.name} data-autofocus={isNew ? '' : undefined}
    oninput={(event) => edit('name', event.currentTarget.value)} autocomplete="off" />

  <span class="nf-label" id={`rule-events-${id}`}>Events</span>
  {#if events.kind === 'custom'}
    <div class="nf-custom" data-custom="events">
      <span class="nf-custom-text">{eventsWords(value, names.className)}<span class="nf-custom-tag">Custom, set through the API. Kept as it is.</span></span>
      <button type="button" class="nf-btn nf-small" data-replace="events" onclick={() => setEvents(replacementEvents(value))}>Replace…</button>
    </div>
  {:else}
    <Segmented name={`rule-events-${id}`} labelledby={`rule-events-${id}`} data-rule-events value={events.kind}
      options={[{ value: 'objects', label: 'People, vehicles or animals' }, { value: 'motion', label: 'Plain motion' }, { value: 'any', label: 'Any event' }]}
      onchange={(kind) => setEvents(kind === 'objects' ? { kind, classes: events.kind === 'objects' ? events.classes : [] } : { kind })} />
    {#if events.kind === 'objects'}
      <div class="nf-chips" data-rule-classes>
        {#each CLASS_CHOICES as choice (choice.code)}
          <button type="button" class="nf-chip" aria-pressed={events.classes.includes(choice.code)} data-class={choice.code} onclick={() => toggleClass(choice.code)}>
            <span class="nf-dot nf-c{choice.code}"></span>{choice.label}
          </button>
        {/each}
      </div>
    {/if}
    <p class="nf-note">None chosen means any of them. People also covers riders, and so does Vehicles. Plain motion is motion with no person, vehicle or animal; Any event includes it.</p>
  {/if}

  {#if leftObjectsCapable}
    <div class="nf-group spaced">
      <div class="nf-row">
        <span class="nf-row-text">
          <label for={`rule-left-objects-${id}`}>Left and removed objects</label>
          <span class="nf-row-help">Only from zones watched for left objects.</span>
        </span>
        <input id={`rule-left-objects-${id}`} type="checkbox" role="switch" class="nf-switch"
          data-rule-left-objects checked={Boolean(value.left_objects)}
          onchange={(event) => edit('left_objects', event.currentTarget.checked)} />
      </div>
    </div>
  {/if}

  <div class="nf-group spaced">
    <PickList title="Cameras" name="cameras" summary={camerasWords(value.cameras ?? [], names).replace(/^every camera$/, 'Every camera')}
      all="Every camera" options={cameras} picked={value.cameras ?? []} gone="Removed camera" onchange={(ids) => edit('cameras', ids)} />
    <PickList title="Zones" name="zones" summary={(value.zones ?? []).length ? zonesWords(value.zones ?? [], names) : 'Any zone'}
      all="Any zone" options={zoneNames} picked={value.zones ?? []} gone="Removed zone" onchange={(ids) => edit('zones', ids)} />
  </div>

  <span class="nf-label">When</span>
  {#if $mode}
    {#if when === 'home'}
      <div class="nf-custom" data-custom="modes">
        <span class="nf-custom-text">{ONLY_WHEN_HOME}<span class="nf-custom-tag">Quiet at Away, and kept as it is.</span></span>
        <button type="button" class="nf-btn nf-small" data-replace="modes" onclick={() => edit('modes', alsoWhenHome(true))}>Replace…</button>
      </div>
    {:else}
      <div class="nf-group">
        <div class="nf-row">
          <span class="nf-row-text"><label for={`rule-home-${id}`}>{ALSO_WHEN_HOME}</label><span class="nf-row-help">{ALSO_WHEN_HOME_HELP}</span></span>
          <label class="nf-switch-hit">
            <input id={`rule-home-${id}`} type="checkbox" role="switch" class="nf-switch" data-rule-home checked={when === 'always'}
              onchange={(event) => edit('modes', alsoWhenHome(event.currentTarget.checked))} />
          </label>
        </div>
      </div>
    {/if}
    {#if !(atKind === 'times' && (!times.days.length || timeProblem))}<p class="nf-note" data-rule-now>{ruleNowWords(value, $mode, now, names.serverZone)}</p>{/if}
  {/if}
  {#if atKind === 'custom'}
    <div class="nf-custom spaced" data-custom="schedule">
      <span class="nf-custom-text">{scheduleWords(value.schedule, names)}<span class="nf-custom-tag">Set through the API, and kept as it is.</span></span>
      <button type="button" class="nf-btn nf-small" data-replace="schedule" onclick={replaceSchedule}>Replace…</button>
    </div>
  {:else}
    <div class="nf-group spaced">
      <div class="nf-row">
        <span class="nf-row-text"><label for={`rule-at-${id}`}>Only at certain times</label></span>
        <label class="nf-switch-hit">
          <input id={`rule-at-${id}`} type="checkbox" role="switch" class="nf-switch" data-rule-at checked={atKind === 'times'}
            onchange={(event) => setAtKind(event.currentTarget.checked ? 'times' : 'any')} />
        </label>
      </div>
      {#if atKind === 'times'}
        <div class="nf-row" data-rule-times>
          <span class="nf-days" role="group" aria-label="Days">
            {#each DAYS as day (day)}
              <button type="button" class="nf-day" aria-pressed={times.days.includes(day)} data-day={day}
                onclick={() => setTimes({ ...times, days: times.days.includes(day) ? times.days.filter((each) => each !== day) : DAYS.filter((each) => each === day || times.days.includes(each)) })}>{DAY_LABELS[day]}</button>
            {/each}
          </span>
          <span class="nf-times">
            <TimeField label="From" data-time="from" minute={times.start} bind:typed={() => typed.start, (start) => { typed = { ...typed, start }; }} onchange={(start) => setTimes({ ...times, start })} />
            to
            <TimeField label="To" data-time="to" minute={times.end} bind:typed={() => typed.end, (end) => { typed = { ...typed, end }; }} onchange={(end) => setTimes({ ...times, end })} />
          </span>
        </div>
      {/if}
    </div>
    {#if atKind === 'times'}
      {#if when !== 'always'}<p class="nf-note" data-rule-both>{bothWords(when)}</p>{/if}
      <p class="nf-note" data-rule-zone>
        Times are the server’s: {names.serverZone}. Past midnight runs into the next day{times.end <= times.start ? ` (${minuteText(times.start)} – ${minuteText(times.end)})` : ''}.
      </p>
    {/if}
  {/if}

  <span class="nf-label">Send</span>
  <div class="nf-group">
    {#if channels.length || value.channel_ids.length}
      <PickList title="To" name="channels" summary={channelsWords(value.channel_ids, names) || 'Choose places'}
        help="Each event goes to every place chosen." options={channels} picked={value.channel_ids}
        gone="A deleted place" onchange={(ids) => edit('channel_ids', ids)} />
    {/if}
    <PickList title="Apple devices" name="apple-devices" summary={appleWords(value, names) || 'Choose people'}
      help={needsPlus($plusAccess) ? NEEDS_PLUS : 'Send to the selected people’s Apple devices that can play recordings from the camera.'}
      options={accounts} picked={value.apple_devices?.account_ids ?? []} gone="A removed person"
      onchange={(ids) => edit('apple_devices', { account_ids: ids, send_end: ids.length > 0 && sendsEnd(value) })} />
    <div class="nf-row">
      <span class="nf-row-text"><label for={`rule-end-${id}`}>Also notify when the event ends</label></span>
      <label class="nf-switch-hit">
        <input id={`rule-end-${id}`} type="checkbox" role="switch" class="nf-switch" checked={sendsEnd(value)}
          onchange={(event) => setEnds(event.currentTarget.checked)} />
      </label>
    </div>
    <div class="nf-row">
      <span class="nf-row-text"><label for={`rule-cooldown-${id}`}>At most once every</label><span class="nf-row-help">For each camera, measured from the start of the event.</span></span>
      {#if cooldownCustom(value.cooldown_us)}
        <span class="nf-value" data-custom="cooldown">{durationWords(value.cooldown_us)} (custom)</span>
        <button type="button" class="nf-btn nf-small" data-replace="cooldown" onclick={replaceCooldown}>Replace…</button>
      {:else}
        <select id={`rule-cooldown-${id}`} class="nf-select" data-rule-cooldown value={String(value.cooldown_us)} onchange={(event) => edit('cooldown_us', Number(event.currentTarget.value))}>
          {#each COOLDOWNS as choice (choice.us)}<option value={String(choice.us)}>{choice.label}</option>{/each}
        </select>
      {/if}
    </div>
  </div>

  {#if trying}
    <div class="spaced">
      <TryDay tried="rule" state={tried} {trials} {day} {yesterday} timeZone={names.serverZone} withWhat="with this rule"
        waiting={noTimes ? 'Set the days and times to see what the rule sends.' : null}
        ondone={hideTry} onday={(next) => { day = next; }} onopen={(next) => { opened = next; }} />
    </div>
  {:else if canTry}
    <div class="spaced"><button type="button" class="nf-btn" disabled={noTimes || gone} onclick={() => { trying = true; }} data-rule-try>Try on Yesterday</button></div>
  {/if}

  {#if problem && (draft.dirty || timeProblem)}<p class="nf-note bad" data-rule-problem>{problem}</p>{/if}
  {#if line}<p class="nf-note {line.tone}" role="status" data-rule-line={line.tone}>{line.text}</p>{/if}
  {#if slow}<p class="nf-note" role="status">{SAVING}</p>{/if}

  {#if leaving}
    <div class="nf-review" data-rule-leaving>
      <p>Discard your changes to this rule?</p>
      <span class="leave-buttons">
        <button type="button" class="nf-btn nf-small" onclick={() => { leaving = false; }}>Keep Editing</button>
        <button type="button" class="nf-btn nf-small nf-danger" data-discard onclick={onclose}>Discard</button>
      </span>
    </div>
  {/if}

  <!-- In the order they are seen, which is the order Tab takes: main first on a phone, where they stack. -->
  <div class="nf-buttons" class:nf-stacked={$phone} data-nf-footer>
    {#snippet deleteButton()}
      {#if !isNew}
        <button type="button" class="nf-btn nf-quiet nf-left" data-rule-delete disabled={busy || offline || gone}
          onclick={() => { if (canWrite()) ondelete({ version: draft.baseline.version, value: draft.baseline.value }); }}>Delete Rule…</button>
      {/if}
    {/snippet}
    {#snippet cancelButton()}<button type="button" class="nf-btn" data-rule-cancel disabled={busy} onclick={cancel}>Cancel</button>{/snippet}
    {#snippet saveButton()}<button type="button" class="nf-btn nf-main" data-rule-save disabled={busy || offline || gone || !!problem || !!reviewing} aria-busy={busy} onclick={save}>Save</button>{/snippet}
    {#if $phone}{@render saveButton()}{@render cancelButton()}{@render deleteButton()}{:else}{@render deleteButton()}{@render cancelButton()}{@render saveButton()}{/if}
  </div>
</SettingsDialog>

{#if opened}
  <TryEvent {opened} onclose={() => { opened = null; }} />
{/if}

<style>
  .spaced {
    margin-top: var(--sw-5);
  }

  .bad {
    color: #ef7b7b;
  }

  .slow {
    color: var(--sw-slow);
  }

  .choice {
    margin: 0 0 var(--sw-3);
    padding: 0;
    border: 0;
  }

  .choice legend {
    margin-bottom: var(--sw-1);
    font-weight: var(--sw-weight-medium);
  }

  .choice label {
    display: flex;
    align-items: center;
    gap: var(--sw-2);
    min-height: 26px;
    color: var(--sw-text-2);
  }

  /* A finger's target on a phone layout, whatever the pointer. */
  @media (max-width: 699px), (pointer: coarse) {
    .choice label {
      min-height: var(--sw-hit-touch);
    }
  }

  .leave-buttons {
    display: flex;
    gap: var(--sw-3);
  }

  @media (min-width: 700px) {
    :global([role="dialog"][aria-modal="true"][data-settings-dialog="rule"]) {
      width: min(calc(100% - 2 * var(--sw-6)), 620px);
    }
  }
</style>
