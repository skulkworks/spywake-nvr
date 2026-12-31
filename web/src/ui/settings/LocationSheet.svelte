<!--
  Add Location… and Edit… on Settings → Storage: a form with Name, Folder and
  Keep free, Cancel and Save. Every PUT carries `purpose` and `reserve_bytes` (the API requires them).

  - **Add** creates a footage location under a new ID with `If-None-Match: *` (4.6 Create); sending it again is safe.
    The ID is the attempt's own: the folder check doesn't count it as another location's, and when
    the mirror brings it after an unclear outcome the attempt is settled, as an edit of it while the sheet is open, or
    with "“Archive” was added." on the footage group once it has closed. Whatever the person typed after it was sent goes into that
    edit, not yet saved: an Add found by sending it again (`exists`), by the read after a lost answer, or by
    the mirror, ends the same way.
  - **Edit** keeps a draft from the item the sheet opened on: Save sends the whole location with `If-Match`. A
    change on another device while it is open says so with Review Changes, and a 412 on Save always goes to the same
    review: each changed field as theirs and yours, then Save again on what the server has now. A field starts on yours
    when the person changed it and on theirs when only the other device did; the person's choice wins.
  - **The images location** changes its name and Keep free only; its folder is moved on the server's computer, so it is
    shown, not edited, and it has no Remove.
  - **Remove Location…** (footage) asks first, in the sheet, then deletes with `If-Match`; a refusal says why in words:
    `in_use` names the cameras that save there, `removal_in_progress` says footage of a camera being removed is still
    being deleted there.
  - **A sent write outlives the sheet**: Save and Remove go through the page's writer, and Add
    through the page's scope, so closing the sheet cancels nothing; an outcome that arrives after it closed goes to the
    page (`onlater`), for the location's row or, when the location is gone, the footage group. Every outcome has a
    line there: "Saved." on the row, "“Archive” was added." on the footage group, or what went
    wrong, keeping any uncertainty. A location deleted on
    another device while the sheet is open says so, in the form, the Remove question and the review alike, with
    nothing left to send, and the sheet stays until the person closes it.
-->
<script module lang="ts">
  import type { RowLine as Line } from './lines';

  /**
   * An outcome that arrived after the sheet closed: for the location's row (`id`), or the footage group (`id` null).
   * `adds`: an Add whose outcome is unclear, by its new location's ID; when the mirror brings that location, the footage
   * group says it was added.
   */
  export type Later = { readonly id: string | null; readonly line: Line | null; readonly adds?: string };

  /** What the controls show (their text), carried from an Add into the Edit of the location it made. */
  export type Carried = { readonly name: string; readonly directory: string; readonly reserve: string };
</script>

<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import type { Storage, StoragePurpose } from '../../lib/sw/api';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { useSettings } from './context';
  import { create, FormDraft, sameValue, type ActionOutcome, type Item, type ItemWriter, type Outcome } from './engine';
  import { pathField } from './fields';
  import { actionLine, CHANGED_WHILE_EDITING, DELETED_ELSEWHERE, outcomeLine } from './lines';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import { onLinux } from './server-kind';
  import SheetOffline from './SheetOffline.svelte';
  import { bytesText, folderTaken, folderValid, LOCATION_FIELDS, locationRefusal, nameValid, reserveBytes, reserveField, type Location } from './storage';
  import { storagePut } from './storage-data';
  import './notifications.css';

  let { id = null, writer = null, mirrored = null, purpose = 'footage', using = [], locations = [], note = null, carried = null, scope, writes, onlater, onadded, onclose }: {
    /** Edit: the location's ID. */
    id?: string | null;
    /** Edit: the page's writer for the location (the row's too). Absent for Add. */
    writer?: ItemWriter<Storage> | null;
    /** Edit: the location as the mirror has it now, to see a change made on another device while the sheet is open. */
    mirrored?: Item<Storage> | null;
    purpose?: StoragePurpose;
    /** The cameras that name this location, for an `in_use` refusal. */
    using?: readonly string[];
    /** Every location, so a folder another one uses is refused before anything is sent. */
    locations?: readonly Location[];
    /** The sheet's own scope: it closes when that ends. */
    scope: Scope;
    /** The page's scope, which Add's create runs in, so closing the sheet doesn't cancel it. */
    writes: Scope;
    /** An outcome that arrived after the sheet closed, for the page to show. */
    onlater: (later: Later) => void;
    /**
     * Add: this attempt's own location was found while the sheet is open and its outcome unclear; the page opens it to
     * edit, with `carried` when the person changed the form since it was sent.
     */
    onadded?: (id: string, note: Line, carried: Carried | null) => void;
    /** A line to open with: an Add that turned into this Edit says the location was added. */
    note?: Line | null;
    /** Edit: values typed into the Add this Edit came from after it was sent; they start in the controls, as edits. */
    carried?: Carried | null;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const { connection, recorder } = session;
  const sheet = untrack(() => scope);
  const pageScope = untrack(() => writes);
  const later = untrack(() => onlater);
  const locationId = untrack(() => id);
  const editing = untrack(() => writer);
  const images = untrack(() => purpose) === 'images';

  const FIELD_NAMES: Readonly<Record<string, string>> = { name: 'Name', directory: 'Folder', reserve_bytes: 'Keep free' };
  const setField = (value: Storage, key: string, field: unknown): Storage => ({ ...value, [key]: field });
  const draft = editing ? new FormDraft<Storage>(editing.begin(), LOCATION_FIELDS, (value, key) => pathField(value, key), setField) : null;
  const start: Storage = draft?.draft ?? { name: '', directory: '', purpose: untrack(() => purpose), reserve_bytes: 0 };
  const typedBefore = untrack(() => carried);
  let name = $state(typedBefore?.name ?? start.name);
  let directory = $state(typedBefore?.directory ?? start.directory);
  let reserve = $state(typedBefore?.reserve ?? reserveField(start.reserve_bytes));
  /**
   * What the fields showed when the form began (or after a review was taken): a field left as it was keeps the stored
   * value exactly, so a rename never rounds Keep free or trims a folder. Only typed text is trimmed.
   */
  let initial = { name: start.name, directory: start.directory, reserve: reserveField(start.reserve_bytes) };
  /** The value the controls stood for when they were set: every save is built from it afresh. */
  let opened: Storage = start;
  /** A review's choices taken and not yet saved: like typing, Cancel asks before discarding them. */
  let chosen = false;
  /** Cancel or Esc asked "Discard your changes?". */
  let discarding = $state(false);
  /** Something typed (or chosen in a review) and not sent. */
  const typed = () => chosen || name !== initial.name || (!images && directory !== initial.directory) || reserve !== initial.reserve;
  let busy = $state(false);
  let line = $state.raw<Line | null>(untrack(() => note));
  let review = $state.raw<{ readonly current: Item<Storage>; readonly rows: ReturnType<NonNullable<typeof draft>['review']> } | null>(null);
  let choices = $state<Record<string, 'theirs' | 'yours'>>({});
  let removing = $state(false);
  /** The server said the location is gone (a save or removal answered so): nothing more can be sent from here. */
  let goneHere = $state(false);
  /** The new location's ID: one for the whole attempt, so Save again after a lost answer is the same create. */
  const newId = crypto.randomUUID();

  const typedReserve = $derived(reserveBytes(reserve));
  /** The other location already using the typed folder. */
  const taken = $derived(images || directory === initial.directory ? null : folderTaken(directory.trim(), locations, untrack(() => id) ?? newId));
  const valid = $derived(nameValid(name) && (images || folderValid(directory)) && typedReserve !== null && !taken);
  const title = editing ? (images ? 'Edit Images Location' : 'Edit Location') : 'Add Location';

  const stopFollowing = sheet.onEnd(() => onclose());
  onDestroy(() => {
    stopFollowing();
    sheet.end();
    // Closed with the Add's outcome still unclear: the footage group keeps the uncertainty until the mirror settles it.
    if (unsettled) later({ id: null, line: { tone: 'bad', text: `Couldn’t confirm that “${unsettled}” was added.` }, adds: newId });
  });

  /**
   * An Add whose outcome is unclear, by the name it was sent with. Its ID is its own, so when the
   * mirror brings it the attempt is settled: the sheet becomes an edit of it, never a duplicate.
   */
  let unsettled = $state<string | null>(null);
  const added = untrack(() => onadded);
  $effect(() => {
    if (editing || !unsettled || busy) return;
    const made = locations.find((each) => each.id === newId);
    if (!made) return;
    unsettled = null;
    untrack(() => settleAdd(made.item.value));
  });

  /**
   * The form's values since the Add was sent, when they differ from what the server stored: compared as the
   * body is built (trimmed, Keep free in bytes), and carried as the controls show them. Null when they match.
   */
  function laterValues(stored: Storage): Carried | null {
    const same = name.trim() === stored.name && directory.trim() === stored.directory && typedReserve === stored.reserve_bytes;
    return same ? null : { name, directory, reserve };
  }

  /**
   * The one way an open Add that found its own location ends: as an edit of it, with whatever the person
   * typed since it was sent still in the controls and not yet saved.
   */
  function settleAdd(stored: Storage) {
    const typedSince = laterValues(stored);
    const text = `“${stored.name}” was added.${typedSince ? ' Your later changes aren’t saved yet.' : ''}`;
    added?.(newId, { tone: 'info', text }, typedSince);
  }

  /** Deleted on another device while the sheet is open: the mirror lost it (not while our own removal is out), or the server said so. */
  const deletedElsewhere = $derived(!!editing && (goneHere || (mirrored === null && !busy)));

  // Changed on another device while the sheet is open: the line offers Review Changes.
  const elsewhere = $derived(draft && mirrored && mirrored.version > draft.baseline.version && !review ? draft.changedElsewhere(mirrored) : []);

  /**
   * The draft from the controls as they are now: a control showing what it opened with keeps the exact value it stood
   * for, any other sends what it shows. Built afresh each time, so a value put back after a refused save is sent as it
   * was stored, never as the refused one.
   */
  function fill() {
    if (!draft) return;
    draft.draft = opened;
    if (name !== initial.name) draft.edit('name', name.trim());
    if (!images && directory !== initial.directory) draft.edit('directory', directory.trim());
    if (reserve !== initial.reserve && typedReserve !== null) draft.edit('reserve_bytes', typedReserve);
  }

  function openReview(current: Item<Storage>) {
    if (!draft) return;
    fill();
    review = { current, rows: draft.review(current) };
    // Each field starts on yours when the person changed it, on theirs when only the other device did.
    const mine = new Set(draft.edited);
    choices = Object.fromEntries(review.rows.map((row) => [row.key, mine.has(row.key) ? 'yours' as const : 'theirs' as const]));
  }

  function takeReview() {
    if (!review || !draft) return;
    draft.resolve(review.current, choices);
    name = draft.draft.name;
    directory = draft.draft.directory;
    reserve = reserveField(draft.draft.reserve_bytes);
    initial = { name, directory, reserve };
    opened = draft.draft;
    chosen = draft.dirty;
    review = null;
    line = null;
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !valid || !settings.canWrite() || !sheet.alive) return;
    busy = true;
    discarding = false;
    unsettled = null;
    line = null;
    try {
      if (editing && draft) {
        fill();
        if (!draft.dirty) {
          onclose();
          return;
        }
        const named = draft.draft.name;
        const outcome = await editing.save(draft.baseline, draft.change());
        if (!sheet.alive) {
          later(laterSave(named, outcome));
          return;
        }
        if (outcome.kind === 'saved' || outcome.kind === 'stopped' || outcome.kind === 'forbidden') {
          onclose();
          return;
        }
        if (outcome.kind === 'gone') {
          goneHere = true;
          return;
        }
        if (outcome.kind === 'review') {
          openReview(outcome.current);
          line = { tone: 'slow', text: `${CHANGED_WHILE_EDITING} Nothing was saved: choose what to keep, then Save.` };
          return;
        }
        line = outcome.kind === 'refused' ? refusedLine(outcome)
          : outcomeLine(outcome, { say: (value) => `“${value.name}”`, shown: draft.draft });
        return;
      }
      const body: Storage = { name: name.trim(), directory: directory.trim(), purpose: 'footage', reserve_bytes: typedReserve ?? 0 };
      const made = await create<Storage>(pageScope.context(settings.engine), {
        target: { key: `storage/${newId}`, href: '/settings/storage', setting: 'New storage location', name: body.name },
        confirms: (value: Storage) => sameValue(storagePut(value), storagePut(body)),
        put: async (signal) => {
          const result = await session.client.putStorage(newId, storagePut(body), { create: true }, signal);
          return result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;
        },
        read: async (signal) => {
          const result = await session.client.storage(newId, signal);
          return result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;
        },
      });
      // Its ID is this attempt's own: found under it (a 412 read, or the read after a lost answer), it was added.
      const found = made.kind === 'exists' || (made.kind === 'unclear' && made.observed !== null && made.observed !== 'gone');
      const added: Line = { tone: 'info', text: `“${body.name}” was added.` };
      if (!sheet.alive) {
        const open = made.kind === 'unclear' && made.observed === null;
        later({ id: null, line: addLater(body.name, made, found), ...(open ? { adds: newId } : {}) });
        return;
      }
      if (made.kind === 'done' || made.kind === 'stopped' || made.kind === 'forbidden') {
        onclose();
        return;
      }
      if (found) {
        const stored = made.kind === 'exists' ? made.value.value : (made.observed as Item<Storage>).value;
        // Unchanged since it was sent: added, and the sheet closes. Changed: those changes go on to the location's
        // edit, through the same path as the mirror's (settleAdd), once the page has it.
        if (!laterValues(stored)) {
          later({ id: null, line: added });
          onclose();
          return;
        }
        unsettled = stored.name;
        line = { tone: 'info', text: `“${stored.name}” was added. Your later changes aren’t saved yet.` };
        return;
      }
      if (made.kind === 'unclear' && made.observed === null) {
        unsettled = body.name;
        line = { tone: 'bad', text: `Couldn’t confirm that “${body.name}” was added.` };
        return;
      }
      line = addLine(made);
    } finally {
      busy = false;
    }
  }

  async function remove() {
    if (busy || !editing || !draft || !settings.canWrite() || !sheet.alive) return;
    busy = true;
    line = null;
    try {
      const named = draft.baseline.value.name;
      const outcome = await editing.remove(draft.baseline);
      if (!sheet.alive) {
        later(laterRemove(named, outcome));
        return;
      }
      if (outcome.kind === 'deleted' || outcome.kind === 'stopped' || outcome.kind === 'forbidden') {
        onclose();
        return;
      }
      removing = false;
      if (outcome.kind === 'gone') {
        goneHere = true;
        return;
      }
      if (outcome.kind === 'refused') line = refusedLine(outcome, false);
      else if (outcome.kind === 'conflict' && outcome.current) {
        openReview(outcome.current);
        line = { tone: 'slow', text: `${CHANGED_WHILE_EDITING} Nothing was removed.` };
      } else {
        line = outcomeLine(outcome, { say: (value) => `“${value.name}”`, shown: draft.draft });
      }
    } finally {
      busy = false;
    }
  }

  /** A save's outcome after the sheet closed: for the location's row, or the footage group when it's gone. */
  function laterSave(named: string, outcome: Outcome<Storage>): Later {
    const id = locationId;
    switch (outcome.kind) {
      case 'saved': return { id, line: { tone: 'info', text: 'Saved.' } };
      case 'stopped': case 'forbidden': return { id, line: null };
      case 'gone': return { id: null, line: { tone: 'slow', text: `“${named}” was already deleted on another device.` } };
      case 'review': return { id, line: { tone: 'slow', text: `${CHANGED_WHILE_EDITING} Your changes to “${named}” weren’t saved.` } };
      case 'refused': return { id, line: refusedLine(outcome) };
      default: return { id, line: draft ? outcomeLine(outcome, { say: (value) => `“${value.name}”`, shown: draft.draft }) : null };
    }
  }

  /** Why an Add didn't go through, in words: the server's reason, or for a 422 without one it knows the folder. */
  function addLine(made: ActionOutcome<Item<Storage>>): Line | null {
    if (made.kind === 'refused') {
      return { tone: 'bad', text: locationRefusal(made, []) ?? `The server didn’t accept this location: ${made.message.replace(/\.$/, '')}.` };
    }
    return actionLine(made, (item) => `“${item.value.name}”`);
  }

  /**
   * An Add's outcome after the sheet closed, for the footage group: added, or not and why, or that
   * it couldn't be confirmed (never both "wasn't added" and "the server has it").
   */
  function addLater(named: string, made: ActionOutcome<Item<Storage>>, found: boolean): Line | null {
    if (made.kind === 'done' || found) return { tone: 'info', text: `“${named}” was added.` };
    if (made.kind === 'stopped' || made.kind === 'forbidden' || made.kind === 'offline') return null;
    if (made.kind === 'unclear') {
      return made.observed === 'gone' ? { tone: 'bad', text: `“${named}” wasn’t added.` } : { tone: 'bad', text: `Couldn’t confirm that “${named}” was added.` };
    }
    const why = addLine(made);
    return why ? { ...why, text: `“${named}” wasn’t added. ${why.text}` } : null;
  }

  /** A removal's outcome after the sheet closed. */
  function laterRemove(named: string, outcome: Outcome<Storage>): Later {
    switch (outcome.kind) {
      case 'deleted': return { id: null, line: { tone: 'info', text: `Removed “${named}”.` } };
      case 'gone': return { id: null, line: { tone: 'slow', text: `“${named}” was already deleted on another device.` } };
      case 'stopped': case 'forbidden': return { id: locationId, line: null };
      case 'refused': return { id: locationId, line: refusedLine(outcome, false) };
      case 'conflict': return { id: locationId, line: { tone: 'slow', text: `Changed on another device a moment ago, so “${named}” wasn’t removed.` } };
      default: return { id: locationId, line: draft ? outcomeLine(outcome, { say: (value) => `“${value.name}”`, shown: draft.draft }) : null };
    }
  }

  /**
   * A refusal in words: the codes the page knows in its own words, the server's reason with refusal_reasons.v1,
   * a 422 without a reason the page knows (the folder) with what the server needs, any other
   * with the server's message. A removal (`write` false) is never refused for its folder.
   */
  function refusedLine(refused: { readonly code: string; readonly message: string; readonly status: number; readonly reason?: string }, write = true): Line {
    const words = locationRefusal(write ? refused : { ...refused, status: 0 }, using);
    return { tone: 'bad', text: words ?? `The server didn’t accept this: ${refused.message.replace(/\.$/, '')}.` };
  }


  function sayField(key: string, value: unknown) {
    if (key === 'reserve_bytes') return typeof value === 'number' ? bytesText(value) : 'none';
    return String(value ?? '');
  }

  /**
   * Cancel and Esc: with something typed and not sent they ask first, inline; asked, or with
   * nothing typed, they close. Once a write is sent they close at once, and the write carries on.
   */
  function cancel() {
    // Deleted on another device: nothing more can be sent from here, wherever the sheet is.
    if (deletedElsewhere) {
      onclose();
      return;
    }
    if (removing) {
      removing = false;
      return;
    }
    if (busy) {
      onclose();
      return;
    }
    if (typed() && !discarding) {
      discarding = true;
      return;
    }
    onclose();
  }
</script>

<SettingsDialog {title} name="location" onclose={cancel}>
  {#if $connection.down}<SheetOffline />{/if}
  {#if removing && draft}
    <div class="text" data-location-remove>
      <p><b>Remove “{draft.baseline.value.name}”?</b></p>
      <p>The server stops using this folder. Footage already in it stays on the drive, but isn’t played or cleaned up any more.</p>
    </div>
    {#if deletedElsewhere}
      <RowLine line={{ tone: 'slow', text: DELETED_ELSEWHERE }} />
    {:else if line}
      <RowLine {line} />
    {/if}
    <div class="nf-buttons" data-sheet-buttons>
      <button type="button" class="nf-btn" data-autofocus onclick={cancel}>Cancel</button>
      <button type="button" class="nf-btn nf-danger" disabled={busy || deletedElsewhere || $connection.down} onclick={remove} data-location-remove-confirm>Remove Location</button>
    </div>
  {:else}
    <form onsubmit={save} data-location-form={editing ? 'edit' : 'add'}>
      {#if review}
        <div class="nf-review" data-location-review>
          <p>Changed on another device while you were editing. Choose what to keep:</p>
          {#each review.rows as row (row.key)}
            <fieldset class="choice" data-review-field={row.key}>
              <legend>{FIELD_NAMES[row.key] ?? row.key}</legend>
              <label><input type="radio" bind:group={choices[row.key]} value="theirs" /> Theirs: {sayField(row.key, row.theirs)}</label>
              <label><input type="radio" bind:group={choices[row.key]} value="yours" /> Yours: {sayField(row.key, row.yours)}</label>
            </fieldset>
          {:else}
            <p>Only fields you didn’t change are different. Save keeps your changes on top of them.</p>
          {/each}
          {#if deletedElsewhere}<RowLine line={{ tone: 'slow', text: DELETED_ELSEWHERE }} />{/if}
          <button type="button" class="nf-btn" disabled={deletedElsewhere} onclick={takeReview} data-review-take>Use These</button>
        </div>
      {:else}
        <label class="field">
          <span>Name</span>
          <input class="nf-field" type="text" bind:value={name} maxlength="64" autocomplete="off" spellcheck="false" data-autofocus data-location-name />
        </label>
        <label class="field">
          <span>Folder</span>
          {#if images}
            <span class="folder" data-location-folder>{directory}</span>
          {:else}
            <input class="nf-field mono" type="text" bind:value={directory} autocomplete="off" spellcheck="false" placeholder={onLinux($recorder?.info.capabilities) ? '/mnt/…' : '/Volumes/…'} data-location-directory />
          {/if}
        </label>
        <p class="nf-note">{images
          ? 'Its folder is changed only on the server’s computer, with the server stopped: Move to another folder on the Storage page has the command.'
          : 'A folder on the server’s computer: an empty one, or one this server used before.'}</p>
        <label class="field">
          <span>Keep free</span>
          <span class="amount"><input class="nf-field" type="text" inputmode="decimal" bind:value={reserve} autocomplete="off" data-location-reserve /> GB</span>
        </label>
        <p class="nf-note">{images ? 'Space kept free on its drive.' : 'Before the drive gets this full, the oldest footage is deleted to make room.'}</p>
        {#if taken}<p class="nf-note bad" data-folder-taken>“{taken.item.value.name}” already uses this folder.</p>{/if}
        {#if typedReserve === null}<p class="nf-note bad">Use a number of GB, such as 100.</p>{/if}
        {#if deletedElsewhere}
          <RowLine line={{ tone: 'slow', text: DELETED_ELSEWHERE }} />
        {:else if elsewhere.length && mirrored}
          {@const now = mirrored}
          <RowLine line={{ tone: 'slow', text: CHANGED_WHILE_EDITING, action: { label: 'Review Changes', kind: 'review' } }} onaction={() => openReview(now)} />
        {/if}
      {/if}
      {#if discarding}<p class="nf-note discard" role="status" data-location-discard>Discard your changes? Cancel again to close without saving.</p>{/if}
      {#if line}<RowLine {line} />{/if}
      <div class="nf-buttons" data-sheet-buttons>
        {#if editing && !images}
          <button type="button" class="nf-btn nf-quiet nf-left" disabled={busy || deletedElsewhere || $connection.down} onclick={() => { removing = true; line = null; }} data-location-remove-open>Remove Location…</button>
        {/if}
        <button type="button" class="nf-btn" onclick={cancel}>Cancel</button>
        <button type="submit" class="nf-btn nf-main" disabled={busy || !valid || !!review || deletedElsewhere || $connection.down} data-location-save>{editing ? 'Save' : 'Add Location'}</button>
      </div>
    </form>
  {/if}
</SettingsDialog>

<style>
  .field {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    margin-top: var(--sw-5);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .field:first-child {
    margin-top: 0;
  }

  .mono,
  .folder {
    font-family: var(--sw-mono);
  }

  .folder {
    font-size: var(--sw-size-caption);
    color: var(--sw-text);
    overflow-wrap: anywhere;
  }

  .amount {
    display: flex;
    align-items: center;
    gap: var(--sw-3);
    color: var(--sw-text-2);
  }

  .amount .nf-field {
    width: 110px;
  }

  .bad {
    color: #ef7b7b;
  }

  .discard {
    color: var(--sw-slow);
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
    display: block;
    overflow-wrap: anywhere;
  }

  @media (max-width: 699px) {
    .nf-buttons {
      flex-direction: column-reverse;
      align-items: stretch;
    }

    .nf-buttons .nf-left {
      margin-right: 0;
    }
  }

  @media (pointer: coarse) {
    .nf-btn,
    .nf-field {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
