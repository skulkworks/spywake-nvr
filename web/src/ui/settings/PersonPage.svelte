<!--
  A person's page, at /settings/people/<ID>: their name and role, What they can see (each
  camera's Live and Recordings, each box saving at once), their devices with Sign Out, and Remove Person…. Every change
  goes through one `ItemWriter` for the person: another admin's change to another camera's grant is kept, one
  to the same camera's grant leaves the conflict line, and the last admin can't stop being one (409 `last_admin`).
  Making yourself a viewer asks first, because Settings closes for you once it's made. Accepted saves follow the
  sign-in. Progress, retries and confirmations belong to this page, and each confirmation has its own scope.
-->
<script lang="ts">
  import './notifications.css';
  import { get } from 'svelte/store';
  import type { Role, User } from '../../lib/sw/api';
  import { describe, versionTag } from '../../lib/sw/control';
  import { CAN_SEND_HELP, CAN_SEND_TITLE, CLIP_LINKS_CAPABILITY } from '../clip-links';
  import { plainEscape, plainKey } from '../keys';
  import { navigate } from '../router';
  import { useSession } from '../session-context';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import DeviceRows from './DeviceRows.svelte';
  import { ItemWriter, type Baseline, type Change, type Item, type Outcome } from './engine';
  import { TALK_CAPABILITY } from '../talk';
  import GrantsTable from './GrantsTable.svelte';
  import { unclearText, UNCONFIRMED, type RowLine } from './lines';
  import { useOwner, type Confirmation } from './owner';
  import PairingSheet from './PairingSheet.svelte';
  import {
    devicesOf, figuresOf, grantConflictLine, grantLineFor, nameChange, NO_ADMIN_DEVICE, otherAdminSignedIn, PEOPLE_REFUSALS, putUserBody,
    readFigures, removeWords, rightChange, rightsOf, rightsWords, roleChange, ROLE_NAMES, sameFigures, saveRow, sendLinksChange, sendLinksSay, sortDevices, sortPeople,
    switchModeChange, switchModeSay, userFields, type Figures, type GrantBox, type Rights,
  } from './people';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';

  let { section, id }: { section: Section; id: string } = $props();

  const session = useSession();
  const owner = useOwner();
  const { people, catalog, recorder, connection } = session;

  const held = $derived($people?.users.get(id) ?? null);
  const itemOf = (person: { readonly version: number; readonly value: User } | null | undefined): Item<User> | null =>
    person ? { version: person.version, value: person.value } : null;

  // One writer for this person while the page is open (the page is made again for another person).
  // svelte-ignore state_referenced_locally
  const personId = id;
  const writer = new ItemWriter<User>({
    target: { key: `user/${personId}`, href: `/settings/people/${personId}`, pages: ['/settings/people', `/settings/people/${personId}`], setting: 'Account settings', name: get(people)?.users.get(personId)?.value.name },
    read: (signal) => session.client.user(personId, signal),
    write: (value, version, signal) => session.client.putUser(personId, putUserBody(value), { match: versionTag(version) }, signal),
    remove: (version, signal) => session.client.deleteUser(personId, versionTag(version), signal),
    fields: userFields,
    mirrored: () => itemOf(get(people)?.users.get(personId)),
  }, owner.engine, itemOf(get(people)?.users.get(personId)));

  /** What the page shows: the server's person with this page's writes still out applied. */
  let shown = $state.raw<Item<User> | null>(writer.shown);
  const changed = () => { shown = writer.shown; };
  $effect(() => {
    const now = itemOf(held);
    if (now) writer.observe(now);
    changed();
  });

  const person = $derived(shown?.value ?? held?.value ?? null);
  const me = $derived($recorder?.session.user_id === id);
  const canTalk = $derived($recorder?.info.capabilities.includes(TALK_CAPABILITY) ?? false);
  const writable = $derived(!$connection.down);
  const devices = $derived($people ? sortDevices(devicesOf($people, id), $people.users, $recorder?.session.principal_id ?? null) : []);

  // --- Lines and saving -------------------------------------------------------------------------------------------
  let lines = $state.raw<ReadonlyMap<string, RowLine>>(new Map());
  const setLine = (key: string, line: RowLine | null) => {
    const next = new Map(lines);
    if (line) next.set(key, line);
    else next.delete(key);
    lines = next;
  };
  type Row = { readonly change: Change<User>; readonly setting?: string; readonly words?: Readonly<Record<string, string>>; readonly say: (user: User) => string; readonly conflict?: (outcome: Outcome<User>) => RowLine | null };
  /** Each row's last change, for its line's button: sent again from what the page has now. */
  const last = new Map<string, Row>();

  /** This page's saves still out, for Remove Person… to send after. */
  const saving = new Set<Promise<unknown>>();
  function save(key: string, row: Row, baseline?: Baseline<User>): boolean {
    if (!owner.canWrite() || !writer.item) return false;
    last.set(key, row);
    const run = saveRow(writer, row.change, { say: row.say, line: (line) => setLine(key, line), changed, words: row.words ?? PEOPLE_REFUSALS, baseline, conflict: row.conflict, setting: row.setting });
    saving.add(run);
    void run.finally(() => saving.delete(run));
    return true;
  }
  function again(key: string) {
    const previous = last.get(key);
    if (previous) save(key, { ...previous, change: { ...previous.change, retry: true } });
  }

  const grantSay = (cameraId: string) => (user: User) => rightsWords(rightsOf(user.grants, cameraId));
  /** A conflict line shown for a checkbox, and the version of the person it was worked out from. */
  type Preview = { readonly line: RowLine; readonly version: number; readonly box: GrantBox };
  const previews = new Map<string, Preview>();
  /** A checkbox: its conflict line names the exact change and what it leaves. */
  function saveGrant(cameraId: string, which: keyof Rights, on: boolean): boolean {
    const camera = ($catalog ?? []).find((each) => each.id === cameraId)?.name ?? 'this camera';
    const box: GrantBox = { cameraId, camera, which, on };
    previews.delete(cameraId);
    return save(`grant:${cameraId}`, {
      change: rightChange(cameraId, which, on),
      say: grantSay(cameraId),
      setting: `${which === 'live' ? 'Live' : 'Recordings'} access to ${camera}`,
      conflict: (outcome) => {
        const line = grantConflictLine(outcome, box);
        if (line && outcome.kind === 'conflict' && outcome.current) previews.set(cameraId, { line, version: outcome.current.version, box });
        return line;
      },
    });
  }
  /** Works a conflict line out again for the person as they are now; false when it was out of date (nothing to send yet). */
  function refreshPreview(cameraId: string, now: Item<User> | null): boolean {
    const preview = previews.get(cameraId);
    if (!preview) return true;
    if (lines.get(`grant:${cameraId}`) !== preview.line) {
      previews.delete(cameraId);
      return true;
    }
    if (!now || now.version === preview.version) return true;
    const line = grantLineFor(now, preview.box);
    if (line.action) previews.set(cameraId, { line, version: now.version, box: preview.box });
    else previews.delete(cameraId);
    setLine(`grant:${cameraId}`, line);
    return false;
  }
  // The person changed again while a conflict line is open: its preview follows.
  $effect(() => {
    const now = itemOf(held);
    void lines;
    for (const cameraId of [...previews.keys()]) refreshPreview(cameraId, now);
  });
  /** The conflict line's button: only when its preview is of the person as they are now. */
  function grantAgain(cameraId: string) {
    if (!refreshPreview(cameraId, writer.item)) return;
    previews.delete(cameraId);
    again(`grant:${cameraId}`);
  }
  const grantLines = $derived(new Map([...lines].filter(([key]) => key.startsWith('grant:')).map(([key, line]) => [key.slice(6), line])));

  // --- Name ---------------------------------------------------------------------------------------------------------
  // The edit's baseline is taken when the field gains focus: leaving it untouched sends nothing, and
  // a rename made elsewhere meanwhile is a conflict, never undone.
  let name = $state('');
  let editingName = $state(false);
  let nameAtFocus = '';
  let nameBase: Baseline<User> | null = null;
  $effect(() => {
    if (!editingName) name = person?.name ?? '';
  });
  function startName() {
    editingName = true;
    nameAtFocus = name;
    nameBase = writer.item ? writer.begin() : null;
  }
  const nameSay = (user: User) => `“${user.name}”`;
  function commitName() {
    editingName = false;
    const wanted = name.trim();
    const base = nameBase;
    nameBase = null;
    if (!person || wanted === nameAtFocus.trim() || wanted === person.name || !base) {
      name = person?.name ?? '';
      return;
    }
    if (!wanted) {
      name = person.name;
      setLine('name', { tone: 'bad', text: 'A person needs a name, so this is still “' + person.name + '”.' });
      return;
    }
    save('name', { change: nameChange(wanted), say: nameSay, setting: 'Name' }, base);
  }

  let emailDraft = $state<string | null>(null);
  let emailBase: Baseline<User> | null = null;
  let choosingPassword = $state(false);
  let password = $state('');
  let accountBusy = $state(false);
  function editEmail(value: string) {
    if (emailDraft === null && writer.item) emailBase = writer.begin();
    emailDraft = value;
  }
  function saveEmail(event: SubmitEvent) {
    event.preventDefault();
    if (emailDraft === null || !emailBase) return;
    const email = emailDraft.trim().toLowerCase();
    if (save('email', {
      change: { fields: ['email'], apply: (value) => ({ ...value, email }) },
      say: (value) => value.email ?? 'Email cleared.',
      setting: 'Email',
      words: { invalid_value: 'Enter a valid email address that no other person uses.' },
    }, emailBase)) {
      emailDraft = null;
      emailBase = null;
    }
  }

  async function setPassword(event: SubmitEvent) {
    event.preventDefault();
    if (!owner.canWrite() || accountBusy) return;
    accountBusy = true;
    const pending = session.client.setPassword(personId, password);
    password = '';
    const answer = await pending;
    accountBusy = false;
    if (answer.ok) choosingPassword = false;
    setLine('password', answer.ok ? { tone: 'info', text: 'Password set.' } : { tone: 'bad', text: describe(answer) });
  }

  async function sendSetupEmail() {
    if (!owner.canWrite() || accountBusy) return;
    accountBusy = true;
    const answer = await session.client.sendSetupEmail(personId);
    accountBusy = false;
    setLine('setup', answer.ok ? { tone: 'info', text: 'Setup email sent.' } : { tone: 'bad', text: describe(answer) });
  }

  // --- Role ---------------------------------------------------------------------------------------------------------
  const ROLES: readonly Role[] = ['admin', 'viewer'];
  let demotingMyself = $state(false);
  const roleSay = (user: User) => ROLE_NAMES[user.role].toLowerCase();
  function chooseRole(role: Role) {
    if (!person || role === person.role || !owner.canWrite()) return;
    if (me && role === 'viewer') {
      adminWarned = false;
      demotingMyself = true;
      return;
    }
    save('role', { change: roleChange(role), say: roleSay });
  }
  /**
   * No admin left with a signed-in device once this person stops being one. Worked out again when
   * the confirmation is confirmed, against the time then: if it now applies and wasn't shown, it is
   * shown and nothing is sent until the person confirms again.
   */
  let adminWarned = $state(false);
  const noAdminDevice = (all: typeof $people) => !!all && person?.role === 'admin' && !otherAdminSignedIn(all, id, session.serverNowUs());
  const lastAdminDevice = $derived(adminWarned || noAdminDevice($people));
  function warnedNow(): boolean {
    if (lastAdminDevice || !noAdminDevice(get(people))) return false;
    adminWarned = true;
    return true;
  }
  function roleKeys(event: KeyboardEvent) {
    if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(event.key)) return;
    // Unmodified only, and not while composing; held, the arrows repeat, as in any list.
    if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.isComposing) return;
    const buttons = [...(event.currentTarget as HTMLElement).querySelectorAll<HTMLButtonElement>('[data-role-option]')];
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (at === -1) return;
    event.preventDefault();
    buttons[(at + 1) % buttons.length].focus();
  }

  // --- Remove -------------------------------------------------------------------------------------------------------
  // The confirmation is bound to the devices and keys it shows: when they change while it is open
  // it asks again with the new figures. When the DELETE is about to be sent (after any save queued ahead of it), they
  // are read from the server once more; if that read differs from what was shown, or the mirror moves while it is out,
  // it asks again and sends nothing. Each confirmation has its own lifetime:
  // Cancel stops its read and an unsent DELETE, and an older attempt's answer does nothing to a newer confirmation.
  let removing = $state.raw<Confirmation | null>(null);
  let removeBusy = $state(false);
  let figures = $state.raw<Figures>({ devices: [], keys: [] });
  let refigured = $state<string | null>(null);
  /** The mirror's figures last seen while the confirmation is open: only a change in them asks again. */
  let mirrored: Figures = { devices: [], keys: [] };
  function askRemove() {
    if (!$people) return;
    removing?.end();
    figures = mirrored = figuresOf($people, id);
    refigured = null;
    removeBusy = false;
    adminWarned = false;
    removing = owner.confirmation();
  }
  function cancelRemove() {
    removing?.end();
    removing = null;
    removeBusy = false;
  }
  const FIGURES_MOVED = 'Their devices or keys changed while this was open. Check what goes with them now.';
  $effect(() => {
    if (!removing || !$people) return;
    const now = figuresOf($people, id);
    if (sameFigures(now, mirrored)) return;
    mirrored = now;
    if (!sameFigures(now, figures)) {
      figures = now;
      refigured = FIGURES_MOVED;
    }
  });
  async function remove() {
    const confirmation = removing;
    if (!confirmation?.alive || !owner.canWrite() || !writer.item || warnedNow()) return;
    removeBusy = true;
    // Sent after anything queued ahead of it, so the check below is made just before it goes.
    while (saving.size) {
      await Promise.allSettled([...saving]);
      if (!confirmation.alive) return;
    }
    const shown = figures;
    const before = get(people);
    const read = await readFigures((page, signal) => session.client.devices(page, signal), (page, signal) => session.client.keys(page, signal), id, confirmation);
    if (read === 'stopped' || !confirmation.alive) return;
    const now = get(people);
    const moved = !before || !now || !sameFigures(figuresOf(before, id), figuresOf(now, id));
    if (!read || moved || !sameFigures(read, shown)) {
      if (read && !moved) figures = read;
      refigured = read ? FIGURES_MOVED : 'Couldn’t check their devices and keys just now, so they weren’t removed. Try again.';
      removeBusy = false;
      return;
    }
    if (!owner.canWrite() || !writer.item) {
      removeBusy = false;
      return;
    }
    const outcome = await writer.remove(writer.begin());
    // Sent: its outcome stays with the row, and only its own confirmation closes.
    if (removing === confirmation) {
      removing = null;
      removeBusy = false;
    }
    confirmation.end();
    if (outcome.kind === 'stopped') return;
    changed();
    switch (outcome.kind) {
      case 'deleted':
      case 'gone':
        navigate('/settings/people');
        return;
      case 'refused':
        setLine('remove', { tone: 'bad', text: PEOPLE_REFUSALS[outcome.code] ?? `The server didn’t accept this: ${outcome.message.replace(/\.$/, '')}.` });
        return;
      case 'conflict':
        setLine('remove', { tone: 'slow', text: `${person?.name ?? 'This person'} was changed on another device a moment ago, so they weren’t removed. Check the page, then remove them again.` });
        return;
      case 'unclear':
        setLine('remove', { tone: 'bad', text: outcome.observed === null ? UNCONFIRMED : unclearText(outcome.observed, (item) => `${item.value.name} still here`) });
        return;
      default:
        setLine('remove', null);
    }
  }

  let pairing = $state(false);
  const everyone = $derived($people ? sortPeople($people.users.values()) : []);
</script>

<SectionPage {section} title={person?.name ?? 'People'} description={null} back={{ href: '/settings/people', label: 'People' }}>
  {#if !$people}
    <p class="quiet" role="status">Loading…</p>
  {:else if !held || !person}
    <p class="quiet" role="status" data-person-gone>This person isn’t on this server any more. <a href="/settings/people">Go to People</a></p>
  {:else}
    <div data-person={id}>
      <SettingsGroup name="person">
        <SettingsRow id="person-name" title="Name" line={lines.get('name') ?? null} onlineaction={() => again('name')}>
          {#snippet control()}
            <input class="pp-input" aria-label="Name" data-person-name bind:value={name} disabled={!writable} maxlength="256"
              data-settings-autosave onfocus={startName} onblur={commitName}
              onkeydown={(event) => {
                if (plainKey(event, 'Enter')) event.currentTarget.blur();
                else if (plainEscape(event) && name !== person?.name) { event.stopPropagation(); event.preventDefault(); name = person?.name ?? ''; event.currentTarget.blur(); }
              }} />
          {/snippet}
        </SettingsRow>
        <SettingsRow id="person-role" title="Role" line={lines.get('role') ?? null} onlineaction={() => again('role')}
          help={person.role === 'admin' ? 'An admin sees every camera and changes this server’s settings.' : 'A viewer sees only the cameras ticked below, and can’t change settings.'}>
          {#snippet control()}
            <div class="seg" role="radiogroup" aria-label="Role" tabindex="-1" onkeydown={roleKeys}>
              {#each ROLES as role (role)}
                <button type="button" role="radio" class="segment" aria-checked={person?.role === role} tabindex={person?.role === role ? 0 : -1}
                  data-role-option={role} disabled={!writable} onclick={() => chooseRole(role)}>{ROLE_NAMES[role]}</button>
              {/each}
            </div>
          {/snippet}
        </SettingsRow>
        <SettingsRow id="person-email" title="Email" line={lines.get('email') ?? null} onlineaction={() => again('email')}>
          {#snippet control()}
            <form class="account-actions" method="post" onsubmit={saveEmail}>
              <input class="pp-input" type="email" aria-label="Email" value={emailDraft ?? person?.email ?? ''} maxlength="254"
                disabled={!writable} oninput={(event) => editEmail(event.currentTarget.value)} />
              <button type="submit" class="pp-link" disabled={!writable || emailDraft === null}>Save Email</button>
            </form>
          {/snippet}
        </SettingsRow>
        <SettingsRow id="person-password" title="Password" line={lines.get('password') ?? null}>
          {#snippet control()}
            {#if choosingPassword}
              <form class="account-actions" method="post" onsubmit={setPassword}>
                <input class="pp-input" type="password" aria-label="New password" autocomplete="new-password" bind:value={password}
                  required minlength="10" placeholder="At least 10 characters" disabled={!writable || accountBusy} />
                <button type="submit" class="pp-link" disabled={!writable || accountBusy}>Save Password</button>
                <button type="button" class="pp-link" disabled={accountBusy} onclick={() => { choosingPassword = false; password = ''; }}>Cancel</button>
              </form>
            {:else}
              <button type="button" class="pp-link" disabled={!writable || accountBusy} onclick={() => { choosingPassword = true; }}>Set Password…</button>
            {/if}
          {/snippet}
        </SettingsRow>
        <SettingsRow id="person-setup" title="Password setup email" line={lines.get('setup') ?? null}
          help={person?.email ? `Emails ${person.name} a link to choose a password. It works for 7 days.` : `Save ${person.name}’s email first.`}>
          {#snippet control()}
            <button type="button" class="pp-link" disabled={!writable || accountBusy || !person?.email} onclick={sendSetupEmail}>Send Setup Email</button>
          {/snippet}
        </SettingsRow>
      </SettingsGroup>

      <SettingsGroup title="What {person.name} can see" name="grants"
        footnote={person.role === 'viewer' ? `Recordings include the timeline, events and saving clips. Seeing a camera doesn’t include hearing it${canTalk ? ' or talking through it' : ''}. Changes apply at once on ${person.name}’s devices.` : undefined}>
        {#if person.role === 'admin'}
          <SettingsRow id="person-everything" title="Every camera, live and recordings, and all settings" help="Admins see everything. Make this person a viewer to choose their cameras." />
        {:else}
          <GrantsTable talk cameras={$catalog ?? []} rights={(cameraId) => rightsOf(person.grants, cameraId)}
            disabled={() => !writable}
            onchange={(cameraId, which: keyof Rights, on) => saveGrant(cameraId, which, on)}
            lines={grantLines} onlineaction={grantAgain} />
        {/if}
      </SettingsGroup>

      <SettingsGroup name="person-mode">
        <SettingsRow id="person-can-switch" title="Can switch Home and Away" line={lines.get('switch-mode') ?? null} onlineaction={() => again('switch-mode')}
          help={person.role === 'admin' ? 'Admins always can.' : 'It changes which alert rules work, for everybody.'}>
          {#snippet control()}
            <label class="nf-switch-hit"><input type="checkbox" role="switch" class="nf-switch" aria-label="Can switch Home and Away" data-person-can-switch
              checked={person?.role === 'admin' || Boolean(person?.can_switch_mode)} disabled={!writable || person?.role === 'admin'}
              onchange={(event) => {
                const box = event.currentTarget;
                if (!save('switch-mode', { change: switchModeChange(box.checked), say: switchModeSay, setting: 'Can switch Home and Away' })) box.checked = !box.checked;
              }} /></label>
          {/snippet}
        </SettingsRow>
        {#if $recorder?.info.capabilities.includes(CLIP_LINKS_CAPABILITY)}
          <SettingsRow id="person-can-send-links" title={CAN_SEND_TITLE} line={lines.get('send-links') ?? null} onlineaction={() => again('send-links')}
            help={person.role === 'admin' ? 'Admins always can.' : CAN_SEND_HELP}>
            {#snippet control()}
              <label class="nf-switch-hit"><input type="checkbox" role="switch" class="nf-switch" aria-label={CAN_SEND_TITLE} data-person-can-send-links
                checked={person?.role === 'admin' || Boolean(person?.may_send_links)} disabled={!writable || person?.role === 'admin'}
                onchange={(event) => {
                  const box = event.currentTarget;
                  if (!save('send-links', { change: sendLinksChange(box.checked), say: sendLinksSay, setting: CAN_SEND_TITLE })) box.checked = !box.checked;
                }} /></label>
            {/snippet}
          </SettingsRow>
        {/if}
      </SettingsGroup>

      <SettingsGroup title="{person.name}’s devices" name="person-devices">
        {#snippet action()}
          <button type="button" class="pp-link" data-person-pair disabled={!writable} onclick={() => { pairing = true; }}>Sign In a New Device…</button>
        {/snippet}
        <DeviceRows {devices} people={$people.users} showPerson={false} />
      </SettingsGroup>

      <SettingsGroup name="remove-person">
        <SettingsRow id="person-remove" title="Remove {person.name}" line={lines.get('remove') ?? null}
          help="Signs out their devices and revokes their keys at once.">
          {#snippet control()}
            <button type="button" class="pp-btn danger" data-remove-person disabled={!writable} onclick={askRemove}>Remove Person…</button>
          {/snippet}
        </SettingsRow>
      </SettingsGroup>
    </div>
  {/if}
</SectionPage>

{#if removing && person}
  <ConfirmSheet name="remove-person" title="Remove {person.name}?" confirm="Remove Person" danger busy={removeBusy}
    onconfirm={remove} oncancel={cancelRemove}>
    {#if refigured}<p class="moved" role="status" data-remove-refigured>{refigured}</p>{/if}
    <p data-remove-words data-remove-devices={figures.devices.length} data-remove-keys={figures.keys.length}>{removeWords(person.name, figures.devices.length, figures.keys.length)}</p>
    {#if me}<p>This is you: this browser is signed out too.</p>{/if}
    {#if lastAdminDevice}<p data-no-admin-device>{NO_ADMIN_DEVICE}</p>{/if}
  </ConfirmSheet>
{/if}

{#if demotingMyself}
  <ConfirmSheet name="demote-myself" title="Make yourself a viewer?" confirm="Make Me a Viewer"
    onconfirm={() => { if (warnedNow()) return; demotingMyself = false; save('role', { change: roleChange('viewer'), say: roleSay }); }}
    oncancel={() => { demotingMyself = false; }}>
    <p>You won’t be able to change this server’s settings, and you’ll see only the cameras an admin gives you. Another admin can make you an admin again.</p>
    {#if lastAdminDevice}<p data-no-admin-device>{NO_ADMIN_DEVICE}</p>{/if}
  </ConfirmSheet>
{/if}

{#if pairing}
  <PairingSheet people={everyone} initial={id} onclose={() => { pairing = false; }} />
{/if}

<style>
  .account-actions {
    display: flex;
    gap: var(--sw-2);
    align-items: center;
    flex-wrap: wrap;
  }

  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .quiet a {
    color: var(--sw-accent);
  }

  .moved {
    color: var(--sw-slow);
    font-weight: var(--sw-weight-semibold);
  }

  .seg {
    display: inline-flex;
    padding: 2px;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .segment {
    min-height: calc(var(--sw-hit-pointer) - 4px);
    box-sizing: border-box;
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: calc(var(--sw-r-control) - 2px);
    background: transparent;
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-small);
    cursor: pointer;
    touch-action: manipulation;
  }

  .segment[aria-checked="true"] {
    background: var(--sw-raised);
    color: var(--sw-text);
    font-weight: var(--sw-weight-semibold);
    box-shadow: 0 0 0 1px var(--sw-hairline-strong);
  }

  @media (pointer: coarse) {
    .segment {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
