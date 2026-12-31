<!--
  Set Up… and Edit… for online storage on Settings → Backup: the owner's own bucket at Backblaze, Cloudflare or another
  store that speaks S3.

  - **New:** the company, the address, the bucket and its key, with the company's own steps behind Show me how. Test tries
    it out and says in words what the key can do and whether copies are locked. Then the backup key when there is none
    yet, and the place is saved last: Cancel before that leaves nothing behind.
  - **Edit:** its name, a new key to the storage (tried out before it is saved) and whether events are copied there.
    Another bucket is another place.

  The storage key is sent once and never read back.
-->
<script lang="ts">
  import './notifications.css';
  import { onDestroy, untrack } from 'svelte';
  import type { BackupPlace, BackupPlaceTest, PutBackupPlace } from '../../lib/sw/api';
  import { versionTag } from '../../lib/sw/control';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import BackupKeyStep from './BackupKeyStep.svelte';
  import { action, create, type EngineContext, type FieldKey, type ItemWriter } from './engine';
  import { DEFAULT_KEEP_DAYS, placeRefusal } from './event-backup';
  import { CHANGED_WHILE_EDITING, DELETED_ELSEWHERE, NOT_ANSWERING, UNCONFIRMED, type RowLine as Line } from './lines';
  import { codeParts } from './on-mac';
  import {
    bareAddress, COMPANIES, companyAt, companyOf, ONLINE, samePlace, speedWords, startingLimit, storeSettings, storeWhy, testLines,
  } from './online-store';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import SheetOffline from './SheetOffline.svelte';

  let { id = null, writer = null, stored = 0, hasKey, scope, context, onclose }: {
    /** Edit: the place, with the page's writer for it and how many copies it has. */
    id?: string | null;
    writer?: ItemWriter<BackupPlace> | null;
    stored?: number;
    /** There is a backup key already. */
    hasKey: boolean;
    scope: Scope;
    context: EngineContext;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const { connection } = session;
  const sheet = untrack(() => scope);
  const editing = untrack(() => writer);
  /** Trying it out sends a few megabytes over a line that may be slow. */
  const patient = untrack(() => ({ ...context, timeoutMs: 120_000 }));
  const newId = untrack(() => id) ?? crypto.randomUUID();
  const makesKey = untrack(() => !hasKey);
  let baseline = editing?.begin() ?? null;
  const start = baseline?.value ?? null;

  let companyId = $state<string>(start ? companyAt(start.settings.endpoint).id : 'b2');
  let address = $state(bareAddress(start?.settings.endpoint));
  let bucket = $state(start?.settings.bucket ?? '');
  let region = $state(start?.settings.region ?? '');
  let keyId = $state(start?.settings.access_key_id ?? '');
  let secret = $state('');
  let name = $state(start?.name ?? '');
  let copies = $state(start?.enabled ?? true);
  let steps = $state(false);
  let test = $state.raw<BackupPlaceTest | null>(null);
  let step = $state<'store' | 'key' | 'stop'>('store');
  let busy = $state<'test' | 'save' | null>(null);
  let line = $state.raw<Line | null>(null);

  const company = $derived(companyOf(companyId));
  const works = $derived(test !== null && !test.error && test.can_add);
  const filled = $derived(address.trim() !== '' && bucket.trim() !== '' && keyId.trim() !== '' && (secret.trim() !== '' || editing !== null));
  const newLogin = $derived(editing !== null && (secret.trim() !== '' || keyId.trim() !== (start?.settings.access_key_id ?? '')));
  const valid = $derived(filled && (!editing || (name.trim() !== '' && name.trim().length <= 64)) && (!newLogin || secret.trim() !== ''));

  const stopFollowing = sheet.onEnd(() => onclose());
  onDestroy(() => {
    stopFollowing();
    sheet.end();
  });

  /** What was tried out is what gets saved. */
  function typed() {
    test = null;
    line = null;
  }
  const settings = () => storeSettings({ address, bucket, region, keyId });

  async function tryOut(): Promise<boolean> {
    test = null;
    line = null;
    busy = 'test';
    const body = { settings: settings(), ...(secret.trim() ? { secret_access_key: secret.trim() } : {}) };
    const outcome = await action(patient, (key, signal) => session.client.testBackupPlace(newId, body, key, signal), { repeats: 0 });
    busy = null;
    if (!sheet.alive) return false;
    if (outcome.kind === 'done') {
      if (outcome.value.error) line = { tone: 'bad', text: storeWhy(outcome.value) ?? 'The storage answered with an error.' };
      else test = outcome.value;
      return !outcome.value.error && outcome.value.can_add;
    }
    if (outcome.kind === 'refused') line = { tone: 'bad', text: placeRefusal(outcome) };
    else if (outcome.kind !== 'stopped') line = { tone: 'bad', text: NOT_ANSWERING };
    return false;
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !valid) return;
    if (editing) await saveEdit(editing);
    else if (!works) await tryOut();
    else if (makesKey) step = 'key';
    else await add();
  }

  async function add() {
    if (busy) return;
    busy = 'save';
    line = null;
    const limit = startingLimit(test?.upload_bps);
    const place: BackupPlace = {
      name: company.name, enabled: true, kind: ONLINE,
      settings: { ...settings(), keep_days: DEFAULT_KEEP_DAYS, video: 'full', ...(limit ? { upload_limit_bps: limit } : {}) },
    };
    const body: PutBackupPlace = { ...place, secret_access_key: secret.trim() };
    const read = (result: Awaited<ReturnType<typeof session.client.backupPlace>>) =>
      (result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result);
    const made = await create<BackupPlace>(context, {
      target: { key: `backup-place/${newId}`, href: '/settings/backup', setting: 'Place for copies', name: body.name },
      confirms: (value) => samePlace(value, place),
      put: async (signal) => read(await session.client.putBackupPlace(newId, body, { create: true }, signal)),
      read: async (signal) => read(await session.client.backupPlace(newId, signal)),
    });
    busy = null;
    if (!sheet.alive) return;
    if (made.kind === 'refused') line = { tone: 'bad', text: placeRefusal(made) };
    else if (made.kind === 'unclear' && (made.observed === null || made.observed === 'gone')) line = { tone: 'bad', text: made.observed ? 'The server didn’t add it. Try again.' : UNCONFIRMED };
    else onclose();
  }

  async function saveEdit(own: ItemWriter<BackupPlace>) {
    const before = baseline!;
    const wanted = { name: name.trim(), enabled: copies };
    if (newLogin) {
      if (!(await tryOut())) return;
      busy = 'save';
      const body: PutBackupPlace = {
        ...before.value, ...wanted, settings: { ...before.value.settings, access_key_id: keyId.trim() }, secret_access_key: secret.trim(),
      };
      const saved = await action(context, (_, signal) => session.client.putBackupPlace(newId, body, { match: versionTag(before.version) }, signal), { repeats: 0 });
      busy = null;
      if (!sheet.alive) return;
      if (saved.kind === 'done') {
        own.observe({ version: saved.value.version, value: saved.value.value });
        // At once, without waiting for its next turn.
        void session.client.tryBackupPlace(newId, false, crypto.randomUUID());
        onclose();
      } else if (saved.kind === 'refused' && saved.status === 412) {
        line = { tone: 'slow', text: `${CHANGED_WHILE_EDITING} Nothing was saved. Close this and open it again.` };
      } else if (saved.kind === 'refused') line = { tone: 'bad', text: placeRefusal(saved) };
      else line = unclear;
      return;
    }
    const fields: FieldKey[] = [];
    if (wanted.name !== before.value.name) fields.push('name');
    if (wanted.enabled !== before.value.enabled) fields.push('enabled');
    if (!fields.length) {
      onclose();
      return;
    }
    busy = 'save';
    const outcome = await own.save(before, {
      fields, review: true,
      apply: (value) => ({
        ...value, ...(fields.includes('name') ? { name: wanted.name } : {}), ...(fields.includes('enabled') ? { enabled: wanted.enabled } : {}),
      }),
    });
    busy = null;
    if (!sheet.alive) return;
    if (outcome.kind === 'refused') line = { tone: 'bad', text: placeRefusal(outcome) };
    else if (outcome.kind === 'unclear') line = unclear;
    else if (outcome.kind === 'gone') line = { tone: 'slow', text: DELETED_ELSEWHERE };
    else if (outcome.kind === 'review' || outcome.kind === 'conflict') changedElsewhere(own);
    else onclose();
  }
  const unclear: Line = { tone: 'bad', text: `${UNCONFIRMED} Close this to see what the server has.` };

  function changedElsewhere(own: ItemWriter<BackupPlace>) {
    baseline = own.begin();
    name = baseline.value.name;
    copies = baseline.value.enabled;
    step = 'store';
    line = { tone: 'slow', text: `${CHANGED_WHILE_EDITING} Nothing was saved. This is what the server has now.` };
  }

  async function stopUsing() {
    if (busy || !editing || !baseline) return;
    busy = 'save';
    line = null;
    const outcome = await editing.remove(baseline);
    busy = null;
    if (!sheet.alive) return;
    if (outcome.kind === 'conflict') changedElsewhere(editing);
    else if (outcome.kind === 'refused') line = { tone: 'bad', text: placeRefusal(outcome) };
    else if (outcome.kind === 'unclear') line = unclear;
    else onclose();
  }

  const title = $derived(step === 'key' ? 'Your backup key' : editing ? 'Edit Place' : 'Your own online storage');
  function dismiss() {
    if (step === 'stop') {
      step = 'store';
      line = null;
    } else onclose();
  }
</script>

{#snippet code(text: string)}{#each codeParts(text) as { code: mono, part }, i (i)}{#if mono}<code>{part}</code>{:else}{part}{/if}{/each}{/snippet}

<SettingsDialog {title} name="backup-store" onclose={dismiss}>
  {#if $connection.down}<SheetOffline />{/if}
  {#if step === 'key'}
    <BackupKeyStep {context} again={false} main="Start Copying" saving={busy === 'save'} {line} onconfirmed={() => void add()} oncancel={onclose} />
  {:else if step === 'stop'}
    <div class="text" data-place-stop>
      <p><b>Stop using this storage?</b></p>
      <p>No more events are sent there, and the server forgets its key.{#if stored}{' '}What is there stays until the bucket’s own rule deletes it, and your backup key still opens it.{/if}</p>
    </div>
    {#if line}<RowLine {line} />{/if}
    <div class="nf-buttons" data-sheet-buttons>
      <button type="button" class="nf-btn" data-autofocus onclick={dismiss}>Cancel</button>
      <button type="button" class="nf-btn nf-danger" disabled={busy !== null || $connection.down} onclick={() => void stopUsing()} data-place-stop-confirm>Stop Using This Storage</button>
    </div>
  {:else}
    <form onsubmit={submit} data-store-form={editing ? 'edit' : 'add'}>
      {#if editing}
        <label class="field">
          <span>Name</span>
          <input class="nf-field" type="text" bind:value={name} maxlength="64" autocomplete="off" spellcheck="false" data-autofocus data-place-name />
        </label>
        <p class="nf-note"><span class="mono">{address} · {bucket}</span></p>
      {:else}
        <p class="lede">A bucket used for nothing else, and a key for that bucket only.
          <button type="button" class="nf-link" aria-expanded={steps} onclick={() => { steps = !steps; }} data-store-steps>{steps ? 'Hide the steps' : 'Show me how'}</button></p>
        <label class="field">
          <span>Company</span>
          <select class="nf-select" bind:value={companyId} onchange={typed} data-autofocus data-store-company>
            {#each COMPANIES as each (each.id)}<option value={each.id}>{each.label}</option>{/each}
          </select>
        </label>
        {#if steps}
          <ol class="steps" data-store-steps-list>
            {#each company.steps as each (each)}<li>{@render code(each)}</li>{/each}
          </ol>
          {#if company.safer}<p class="nf-note">{@render code(company.safer.text)}</p><p class="nf-note"><code>{company.safer.command}</code></p>{/if}
        {/if}
        <label class="field">
          <span>{company.id === 'b2' ? 'Endpoint' : 'Address'}</span>
          <input class="nf-field mono" type="text" bind:value={address} oninput={typed} autocomplete="off" autocapitalize="off" spellcheck="false" placeholder={company.address} data-store-address />
        </label>
        <div class="pair">
          <label class="field">
            <span>Bucket</span>
            <input class="nf-field mono" type="text" bind:value={bucket} oninput={typed} autocomplete="off" autocapitalize="off" spellcheck="false" data-store-bucket />
          </label>
          {#if company.id === 'other'}
            <label class="field">
              <span>Region, if it has one</span>
              <input class="nf-field mono" type="text" bind:value={region} oninput={typed} autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="us-east-1" data-store-region />
            </label>
          {/if}
        </div>
      {/if}
      <div class="pair">
        <label class="field">
          <span>{company.keyId}</span>
          <input class="nf-field mono" type="text" bind:value={keyId} oninput={typed} autocomplete="off" autocapitalize="off" spellcheck="false" data-store-key-id />
        </label>
        <label class="field">
          <span>{company.key}</span>
          <input class="nf-field mono" type="password" bind:value={secret} oninput={typed} autocomplete="new-password" placeholder={editing ? 'Unchanged' : ''} data-store-key />
        </label>
      </div>
      {#if editing}
        <p class="nf-note">For a new key to the same bucket, enter both. It is tried out before it is saved.</p>
        <label class="switch">
          <span>Backup enabled<small>Off pauses it. Your settings, your key and the copies there all stay.</small></span>
          <span class="nf-switch-hit"><input type="checkbox" role="switch" class="nf-switch" bind:checked={copies} aria-label="Backup enabled" data-place-enabled /></span>
        </label>
      {/if}
      {#if busy === 'test'}<p class="nf-note" role="status">Trying it out. On a slow line this takes a minute.</p>{/if}
      {#if test && !editing}
        <ul class="shown" data-store-test>
          {#each testLines(test, company) as each (each.text)}
            <li class={each.tone} data-store-line={each.tone}>
              <svg class="ic" viewBox="0 0 20 20" aria-hidden="true">
                {#if each.tone === 'good'}<path d="M4 10.5l4 4 8-9" />{:else if each.tone === 'slow'}<path d="M10 3.5 17.5 16.5h-15z" /><path d="M10 8.5v3.5M10 14.3v.2" />{:else}<path d="M10 9.5v4.5M10 6.3v.2" /><circle cx="10" cy="10" r="7" />{/if}
              </svg>
              <span>{@render code(each.text)}</span>
            </li>
          {/each}
          {#if test.upload_bps}
            <li class="info">
              <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M10 9.5v4.5M10 6.3v.2" /><circle cx="10" cy="10" r="7" /></svg>
              <span>Your line sent {speedWords(test.upload_bps)}; copies will use at most half.</span>
            </li>
          {/if}
        </ul>
      {/if}
      {#if line}<RowLine {line} />{/if}
      <div class="nf-buttons" data-sheet-buttons>
        {#if editing}
          <button type="button" class="nf-btn nf-quiet nf-left" disabled={busy !== null || $connection.down} onclick={() => { step = 'stop'; line = null; }} data-place-stop-open>Stop Using This Storage…</button>
        {:else if works}
          <button type="button" class="nf-btn nf-left" disabled={busy !== null || $connection.down} onclick={() => void tryOut()} data-store-again>Test Again</button>
        {/if}
        <button type="button" class="nf-btn" onclick={onclose}>Cancel</button>
        <button type="submit" class="nf-btn nf-main" disabled={busy !== null || !valid || $connection.down} data-store-next>
          {editing ? 'Save' : !works ? (busy === 'test' ? 'Testing…' : 'Test') : makesKey ? 'Next: Your Key' : 'Start Copying'}</button>
      </div>
    </form>
  {/if}
</SettingsDialog>

<style>
  .lede {
    margin: 0;
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .steps {
    margin: var(--sw-4) 0 0;
    padding: 12px 14px 12px 32px;
    border-radius: var(--sw-r-card);
    background: var(--sw-raised);
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .steps li + li {
    margin-top: 6px;
  }

  code {
    font-family: var(--sw-mono);
    font-size: 0.95em;
    color: var(--sw-text);
    overflow-wrap: anywhere;
  }

  .field {
    display: flex;
    flex: 1;
    flex-direction: column;
    gap: var(--sw-2);
    min-width: 0;
    margin-top: var(--sw-5);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .field:first-child:not(.pair .field) {
    margin-top: 0;
  }

  .pair {
    display: flex;
    gap: var(--sw-5);
  }

  .mono {
    font-family: var(--sw-mono);
  }

  .shown {
    margin: var(--sw-5) 0 0;
    padding: 0;
    list-style: none;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .shown li {
    display: flex;
    gap: var(--sw-3);
    margin-top: var(--sw-3);
  }

  .shown .good .ic {
    color: var(--sw-live);
  }

  .shown .slow {
    color: var(--sw-slow);
  }

  .ic {
    width: 14px;
    height: 14px;
    flex: none;
    margin-top: 1px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .switch {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-5);
    margin-top: var(--sw-6);
    font-size: var(--sw-size-small);
  }

  .switch small {
    display: block;
    margin-top: 2px;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .text {
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .text p {
    margin: 0 0 10px;
  }

  .text b {
    color: var(--sw-text);
  }

  @media (max-width: 699px) {
    .pair {
      flex-direction: column;
      gap: 0;
    }
  }
</style>
