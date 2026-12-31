<!--
  The zones and masks editor: a sheet the camera page's Zones
  and masks group opens from Add Zone…, Add Mask… and each zone or mask in its list. It shows the camera's still (the
  one the group shows, refreshed while it is open; never live video), or for a Disabled camera the same empty frame
  with "No picture while the camera is disabled.", with the camera's other zones and masks faint and the one being
  edited on top (`OutlineCanvas`).

  The limits of 1.6 are checked as the person draws, with the reason under the picture and Save unavailable while one
  fails: an outline closed, 3 to 64 points, no crossing edges, not too small; a name trimmed to 1 to 64 characters and
  unique among this camera's zones (or masks); at most 32 of each on a camera. The server is still the authority: a
  refusal shows under the buttons.

  Saving goes through the save engine. A new one is a create with one ID for the whole attempt (saving again after no
  answer never makes a second); when an item with that ID arrives (a create whose answer was lost), it is this
  editor's own, never a duplicate or one more toward the 32, and the editor goes on as an edit of it. An edit is a form sent whole with If-Match of the version the editor opened; a change
  made on another device, whether the mirror shows it first or a 412 does, is reviewed field by field with both
  outlines drawn (theirs dashed), and is never overwritten silently. While a save is out or a review is open, nothing
  in the form can change (what is saved is what was sent), and a save that takes more than a second says "Saving…".
  Try on Yesterday (analysis.trials.v1) shows what the outline would have done to a day that has been (`TryDay`), under
  the outline's tools: it stays open and is asked again when a point is let go, the saved outline is dashed, and each
  of the day's events is a dot on the picture, filled when it is in the zone or goes under the mask. A picture of the result opens over the sheet, which keeps its outline.
  Cancel and Esc never save, and ask first when something was changed. The sheet belongs to its scope (the sign-in and the camera page): when that ends, it closes.
-->
<script lang="ts" module>
  import type { Area, AreaKind } from './area-writes';

  /** One of this camera's zones or masks, as the mirror has it. */
  export type Listed = { readonly kind: AreaKind; readonly id: string; readonly version: number; readonly value: Area };
</script>

<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import type { MaskAppliesTo, Point, Trial } from '../../lib/sw/api';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { AREA_FIELDS, areaAdapter, areaField, createArea, LEFT_OBJECTS_CAPABILITY, sameArea, setAreaField, unclearSettled, type Area as AreaValue } from './area-writes';
  import CameraStill from './CameraStill.svelte';
  import ClassChips from './ClassChips.svelte';
  import { useSettings } from './context';
  import { FormDraft, ItemWriter, SLOW_MS, type Item, type Progress } from './engine';
  import { areaRefusal, CHANGED_WHILE_EDITING, SAVING, UNCONFIRMED, type RowLine as Line } from './lines';
  import OutlineCanvas from './OutlineCanvas.svelte';
  import { MAX_PER_CAMERA, nameProblem, OUTLINE_WORDS, outlineProblem } from './polygon';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import Segmented from './Segmented.svelte';
  import SheetOffline from './SheetOffline.svelte';
  import { DayTrials, dayName, trialServer, TRIALS_CAPABILITY, yesterdayOf, type Opened, type TryState } from './try-day';
  import TryDay from './TryDay.svelte';
  import TryEvent from './TryEvent.svelte';
  import './notifications.css';

  let { kind, cameraId, cameraDisabled, id, outline: drawn = null, areas, scope, onclose }: {
    kind: AreaKind;
    cameraId: string;
    /** A Disabled camera has no picture: the editor draws on an empty frame. */
    cameraDisabled: boolean;
    /** The zone or mask being edited; null for a new one. */
    id: string | null;
    /** The outline a new zone starts with (Save as Zone in an area search); null to draw one. */
    outline?: readonly Point[] | null;
    /** Every zone and mask of this camera, from the mirror, kept current while the editor is open. */
    areas: readonly Listed[];
    /** The sheet's own scope, inside the camera page's: it ends when the page goes or the sign-in ends. */
    scope: Scope;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const { connection } = settings;
  const { recorder } = session;
  const sheet = untrack(() => scope);
  const context = sheet.context(settings.engine);
  /** The zone or mask being edited: the one opened, or a new one's own once the server has it (`adopt`). */
  let editing = $state<string | null>(untrack(() => id));
  const itemKind = untrack(() => kind);
  const noun = itemKind;

  /** This zone or mask as the mirror has it now (null for a new one, or once it is deleted elsewhere). */
  const current = $derived(editing ? areas.find((each) => each.id === editing && each.kind === itemKind) ?? null : null);
  const currentItem = (): Item<Area> | null => (current ? { version: current.version, value: current.value } : null);
  const opened = untrack(currentItem);

  // An edit is a form over the item it opened on; a new one starts empty, with its ID chosen once for the attempt.
  const newId = untrack(() => editing) ? null : crypto.randomUUID();
  let writer = untrack(() => editing) && opened ? new ItemWriter(areaAdapter(session.client, itemKind, untrack(() => editing)!, currentItem), context, opened) : null;
  let draft = writer ? new FormDraft<Area>(writer.begin(), AREA_FIELDS[itemKind], areaField, setAreaField) : null;
  const leftObjectsSupported = $derived($recorder?.info.capabilities.includes(LEFT_OBJECTS_CAPABILITY) ?? false);
  const start: Area = draft?.draft ?? (itemKind === 'zone'
    ? { camera_id: untrack(() => cameraId), name: '', polygon: [...(untrack(() => drawn) ?? [])], classes: [], ...(untrack(() => leftObjectsSupported) ? { left_objects: false } : {}) }
    : { camera_id: untrack(() => cameraId), name: '', polygon: [], applies_to: 'motion' });

  let name = $state(start.name);
  let points = $state<Point[]>([...start.polygon]);
  let closed = $state(start.polygon.length > 0);
  let selected = $state<number | null>(null);
  let classes = $state<number[]>([...(start.classes ?? [])]);
  let leftObjects = $state(Boolean(start.left_objects));
  let appliesTo = $state<MaskAppliesTo>(start.applies_to ?? 'motion');
  let busy = $state(false);
  let line = $state.raw<Line | null>(null);
  let discarding = $state(false);
  let canvas: OutlineCanvas | undefined = $state();
  let form: HTMLFormElement | undefined = $state();
  let nameInput: HTMLInputElement | undefined = $state();
  /** A change made elsewhere, being reviewed: the item as the server has it, and each field as theirs and yours. */
  let review = $state.raw<{ readonly current: Item<Area>; readonly rows: ReturnType<FormDraft<Area>['review']> } | null>(null);
  let choices = $state<Record<string, 'theirs' | 'yours'>>({});
  /** Nothing in the form changes while a save is out or a review is open: what is saved is what was sent. */
  const frozen = $derived(busy || !!review);
  /** The version a mirror change was last offered for review at, so the same change isn't offered twice. */
  let offered = $state<number | null>(null);

  const stopFollowing = sheet.onEnd(() => onclose());
  onDestroy(() => {
    stopFollowing();
    sheet.end();
  });

  // The writer hears of every mirror change to this item.
  $effect(() => {
    const item = currentItem();
    if (item) untrack(() => writer?.observe(item));
  });

  /**
   * The top-level classes a zone can name (from `/info`), named as a person reads them; none chosen means any. Code 0,
   * what the detector couldn't name (Unknown), isn't something an owner sets a zone up for, so it isn't offered; but a
   * zone that has it shows it, chosen, so it can be seen and turned off (and once off, it isn't offered again here).
   */
  const capitalised = (name: string) => name.charAt(0).toLocaleUpperCase('en-GB') + name.slice(1);
  const infoClasses = $derived(($recorder?.info.classes ?? []).filter((each) => each.parent === null || each.parent === undefined));
  let offerUnknown = $state(false);
  $effect(() => {
    if (classes.includes(0)) untrack(() => { offerUnknown = true; });
  });
  const topClasses = $derived([
    ...(offerUnknown && !infoClasses.some((each) => each.code === 0) ? [{ code: 0, name: 'Unknown' }] : []),
    ...infoClasses.filter((each) => each.code !== 0 || offerUnknown).map((each) => ({ code: each.code, name: capitalised(each.name) })),
  ]);
  /** A new one's own item, once the server has it under its ID (its create's answer may have been lost). */
  const mine = $derived(newId && !editing ? areas.find((each) => each.kind === itemKind && each.id === newId) ?? null : null);
  const others = $derived(areas.filter((each) => !(each.kind === itemKind && (each.id === editing || each.id === newId))));
  const sameKind = $derived(others.filter((each) => each.kind === itemKind));
  const full = $derived(!editing && sameKind.length >= MAX_PER_CAMERA);
  /**
   * Whether the mirror has had this zone or mask: one it had and lost was deleted elsewhere. One this editor knows the
   * server has (from a save's answer or a read) but the mirror hasn't shown yet isn't gone.
   */
  let mirrored = $state(untrack(() => !!current));
  $effect(() => {
    if (current) untrack(() => { mirrored = true; });
  });
  const gone = $derived(!!editing && !current && mirrored);

  const outline = $derived(outlineProblem(points, closed));
  const named = $derived(nameProblem(name, sameKind.map((each) => each.value.name), noun));
  /** Why the outline can't be saved now (or this one can't be saved at all): said under the picture. */
  const pictureProblem = $derived(full
    ? `This camera has ${MAX_PER_CAMERA} ${noun}s, the most it can have. Delete one to add another.`
    : gone ? `This ${noun} was deleted on another device.`
      : outline && outline !== 'open' ? OUTLINE_WORDS[outline] : null);
  /** The name's problem is said under it once something was typed or the outline is closed, so an empty form isn't red. */
  let nameTouched = $state(untrack(() => !!editing));

  /** What the last create sent: when its item arrives with the form as it was then, the form shows what was stored. */
  let created: AreaValue | null = null;
  // A new one's own item arrived (its create went through, though its answer may have been lost): from now on this
  // is an edit of it, against the version the server has. The form shows what the server stored, unless the person
  // changed it since that create, which then stays as their change to it.
  $effect(() => {
    const item = mine;
    if (!item || busy) return;
    untrack(() => adopt({ version: item.version, value: item.value }));
  });
  function adopt(item: Item<AreaValue>) {
    if (!newId || editing) return;
    const asSent = created !== null && sameArea(itemKind, value(), created);
    rebase(item);
    if (!asSent) {
      line = { tone: 'info', text: SAVED_EARLIER };
      return;
    }
    name = item.value.name;
    points = [...item.value.polygon];
    closed = points.length > 0;
    classes = [...(item.value.classes ?? [])];
    leftObjects = Boolean(item.value.left_objects);
    appliesTo = item.value.applies_to ?? 'motion';
    selected = null;
  }
  /**
   * From now on the form is an edit of `item`, the zone or mask as the server has it (its version the baseline),
   * whatever the form holds: a new one becomes an edit of its own item, and an edit goes on from the version saved.
   */
  function rebase(item: Item<AreaValue>) {
    const target = editing ?? newId!;
    editing = target;
    unclearSent = null;
    writer = new ItemWriter(areaAdapter(session.client, itemKind, target, currentItem, item.value), context, item);
    draft = new FormDraft<Area>(writer.begin(), AREA_FIELDS[itemKind], areaField, setAreaField);
    // A newer version the mirror already has is reviewed at Save (a 412), never taken in silently.
    const now = currentItem();
    if (now) writer.observe(now);
    offered = item.version;
  }

  const SAVED_EARLIER = 'Saved the earlier version. Your later changes aren’t saved yet.';
  /**
   * The server has `item` from an earlier save of this form (its answer known only now). When the form still holds
   * the same, there is nothing left to save and the sheet closes; when the person changed it since, the sheet stays
   * open with their changes, as an edit of what was saved.
   */
  function savedEarlier(item: Item<AreaValue>) {
    if (sameArea(itemKind, value(), item.value)) {
      onclose();
      return;
    }
    rebase(item);
    line = { tone: 'info', text: SAVED_EARLIER };
  }

  const nameShown = $derived(named && (nameTouched || closed) ? named : null);
  /** Why Save is unavailable now; null when it can be sent. */
  const problem = $derived(pictureProblem ?? named);

  /** What to do next while drawing: the editor's instructions, under the picture. */
  const hint = $derived(!closed
    ? points.length === 0 ? 'Click or tap on the picture to add the first point.'
      : points.length < 3 ? 'Add more points: at least 3.'
        : 'Add more points, or close the outline: click its first point, or Close Outline.'
    : 'Drag a point to move it, a + on an edge to add a point there, or the inside to move it all.');

  /** What the form holds now, as an area. */
  function value(): Area {
    if (itemKind !== 'zone') {
      return { camera_id: start.camera_id, name, polygon: points, applies_to: appliesTo };
    }
    return {
      camera_id: start.camera_id,
      name,
      polygon: points,
      classes,
      ...(leftObjectsSupported ? { left_objects: leftObjects } : {}),
    };
  }

  function fill() {
    if (!draft) return;
    const now = value();
    for (const key of AREA_FIELDS[itemKind]) {
      if (key === 'left_objects' && !leftObjectsSupported) continue;
      draft.edit(key, areaField(now, key));
    }
  }

  const changed = () => {
    if (draft) {
      fill();
      return draft.dirty || !closed;
    }
    return name.trim() !== '' || points.length > 0 || classes.length > 0 || leftObjects || appliesTo !== 'motion';
  };

  // A change elsewhere while the form is open: "Changed on another device while you were editing." with Review
  // Changes, once for each version that changed something the form shows.
  $effect(() => {
    const item = currentItem();
    untrack(() => {
      if (!draft || !item || review || busy || item.version <= draft.baseline.version || offered === item.version) return;
      if (!draft.changedElsewhere(item).length) return;
      offered = item.version;
      line = { tone: 'slow', text: CHANGED_WHILE_EDITING, action: { label: 'Review Changes', kind: 'review' } };
    });
  });

  /** The first control in `root` that can take the focus now (none that is disabled, itself or by its fieldset). */
  const firstEnabled = (root: Element | null | undefined) =>
    root?.querySelector<HTMLElement>('input:enabled, button:enabled, select:enabled, textarea:enabled') ?? null;
  /** Whether `element` can take the focus now. */
  const enabled = (element: HTMLElement | null | undefined): element is HTMLElement => !!element && element.isConnected && !element.matches(':disabled');

  /** Whether the person's outline was closed when the review began: keeping it keeps that too. */
  let closedBefore = false;
  /** A review opens with the focus on its first control, inside the sheet (the form's own controls are unavailable). */
  function startReview(item: Item<Area>) {
    if (!draft) return;
    fill();
    closedBefore = closed;
    review = { current: item, rows: draft.review(item) };
    choices = Object.fromEntries(review.rows.map((row) => [row.key, 'yours' as const]));
    discarding = false;
    void tick().then(() => firstEnabled(form?.querySelector('[data-area-review]'))?.focus());
  }

  /**
   * Review Changes: each choice taken, the result shown in the form against the version reviewed, ready to save. The
   * person's own outline is kept exactly, open or closed (an open one still has to be closed before Save); theirs
   * is always closed.
   */
  function takeReview() {
    if (!review || !draft) return;
    draft.resolve(review.current, choices);
    const next = draft.draft;
    name = next.name;
    points = [...next.polygon];
    closed = choices.polygon === 'theirs' ? points.length > 0 : closedBefore;
    classes = [...(next.classes ?? [])];
    leftObjects = Boolean(next.left_objects);
    appliesTo = next.applies_to ?? 'motion';
    selected = null;
    offered = review.current.version;
    review = null;
    line = null;
    // The review's controls are gone: the focus goes to Name, which can be changed again.
    void tick().then(() => { if (enabled(nameInput)) nameInput.focus(); else firstEnabled(form)?.focus(); });
  }

  function cancel() {
    if (busy) return;
    if (changed() && !discarding) {
      discarding = true;
      return;
    }
    onclose();
  }

  /** A refusal in words: the server's reason with refusal_reasons.v1, otherwise its message. */
  const refusedLine = (refused: { readonly message: string; readonly reason?: string }): Line => ({
    tone: 'bad',
    text: areaRefusal(noun, refused),
  });

  async function save(event?: SubmitEvent, retry = false) {
    event?.preventDefault();
    if (busy || problem || outline || review || !settings.canWrite() || !sheet.alive) return;
    discarding = false;
    line = null;
    unclearItem = null;
    busy = true;
    // A save that takes more than a second says so; the line is replaced by the outcome's, or goes.
    const saving: Line = { tone: 'info', text: SAVING };
    const slow = setTimeout(() => { if (busy && line === null) line = saving; }, SLOW_MS);
    const focused = document.activeElement as HTMLElement | null;
    try {
      if (!writer || !draft) {
        created = value();
        const outcome = await createArea(context, session.client, itemKind, newId!, created);
        if (!sheet.alive) return;
        switch (outcome.kind) {
          case 'done':
          case 'exists':
            // Made now, or by an earlier send whose answer was lost (this attempt's ID): what was stored is compared
            // with what the form holds now, which may have changed since that earlier send.
            savedEarlier(outcome.value);
            return;
          case 'stopped':
          case 'forbidden':
            onclose();
            return;
          case 'refused':
            line = refusedLine(outcome);
            return;
          case 'unclear':
            if (outcome.observed && outcome.observed !== 'gone') {
              savedEarlier(outcome.observed);
              return;
            }
            line = {
              tone: 'bad',
              text: outcome.observed === 'gone' ? `${UNCONFIRMED} It isn’t on the server now.` : UNCONFIRMED,
              action: { label: 'Try Again', kind: 'try-again' },
            };
            return;
          default:
            return;
        }
      }
      fill();
      if (!draft.dirty) {
        onclose();
        return;
      }
      const sent = draft.draft;
      unclearSent = null;
      const outcome = await writer.save(draft.baseline, { ...draft.change(), retry }, (step) => heard(step, sent));
      if (!sheet.alive) return;
      switch (outcome.kind) {
        case 'saved':
        case 'stopped':
        case 'forbidden':
          onclose();
          return;
        case 'review':
          line = { tone: 'slow', text: `${CHANGED_WHILE_EDITING} Nothing was saved: choose what to keep, then Save.` };
          startReview(outcome.current);
          return;
        case 'conflict':
          line = { tone: 'slow', text: `${CHANGED_WHILE_EDITING} Nothing was saved, and what it is now couldn’t be read.`, action: { label: 'Try Again', kind: 'try-again' } };
          return;
        case 'gone':
          line = { tone: 'slow', text: `This ${noun} was deleted on another device, so your changes weren’t saved.` };
          return;
        case 'refused':
          line = refusedLine(outcome);
          return;
        case 'unclear':
          unclearSent = sent;
          settle(outcome.observed, sent);
          return;
        default:
          return;
      }
    } finally {
      clearTimeout(slow);
      if (line === saving) line = null;
      busy = false;
      // The control that had the focus was unavailable while the save was out, so the focus may have left the sheet:
      // it goes back there, so the keyboard (and Esc) still work.
      // Never a disabled control (Name is, during a review): the one that had it, else Name, else the first that can.
      if (sheet.alive) void tick().then(() => {
        if (!form || form.contains(document.activeElement)) return;
        (enabled(focused) && form.contains(focused) ? focused : enabled(nameInput) ? nameInput : firstEnabled(form))?.focus();
      });
    }
  }

  /** The value an unclear save sent, while what the server has is still to be found (a later read settles it). */
  let unclearSent: AreaValue | null = null;
  /**
   * What the server has after an unclear save: what was sent (saved: the sheet closes, unless the person changed the
   * form since, which then stays open as an edit of the saved version), nothing, or something else to review.
   */
  function settle(observed: Item<AreaValue> | 'gone' | null, sent: AreaValue) {
    switch (unclearSettled(itemKind, observed, sent)) {
      case 'saved':
        unclearSent = null;
        savedEarlier(observed as Item<AreaValue>);
        return;
      case 'gone':
        unclearSent = null;
        line = { tone: 'bad', text: `${UNCONFIRMED} It isn’t on the server now.` };
        return;
      case 'different':
        unclearSent = null;
        unclearItem = observed as Item<AreaValue>;
        line = { tone: 'bad', text: `${UNCONFIRMED} The server has something else now: review it before saving again.`, action: { label: 'Review Changes', kind: 'review' } };
        return;
      default:
        line = { tone: 'bad', text: UNCONFIRMED };
    }
  }
  /** What the server had after an unclear save, when it wasn't what was sent: Review Changes reviews it. */
  let unclearItem: Item<AreaValue> | null = null;
  /** A later read of an unclear save (after the event socket is back), while nothing newer was sent. */
  function heard(step: Progress<AreaValue>, sent: AreaValue) {
    if (step.kind === 'read' && sheet.alive && unclearSent === sent && !busy) settle(step.observed, sent);
  }

  /** A class chip pressed: in or out of the list, which stays in code order (and keeps any code the chips don't offer). */
  function toggleClass(code: number) {
    if (frozen) return;
    // Unknown turned off isn't offered again in this editor.
    if (code === 0 && classes.includes(0)) offerUnknown = false;
    classes = classes.includes(code) ? classes.filter((each) => each !== code) : [...classes, code].sort((a, b) => a - b);
  }

  function removePoint() {
    if (!points.length || frozen) return;
    canvas?.removePoint(selected !== null && selected < points.length ? selected : points.length - 1);
  }

  function startOver() {
    if (frozen) return;
    points = [];
    closed = false;
    selected = null;
  }

  // --- Trying it on a day that has been ---
  const canTry = $derived($recorder?.info.capabilities.includes(TRIALS_CAPABILITY) ?? false);
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const yesterday = yesterdayOf(session.serverNowUs(), untrack(() => timeZone));
  let trying = $state(false);
  let day = $state(yesterday);
  let tried = $state.raw<TryState>({ kind: 'off' });
  let moving = $state(false);
  let openedEvent = $state.raw<Opened | null>(null);
  const trials = new DayTrials(trialServer(session.client), (next) => { tried = next; });
  onDestroy(() => trials.stop());
  const trialShown = $derived<Trial | null>(tried.kind === 'answer' ? tried.trial : tried.kind === 'asking' ? tried.before : null);
  // Asked when something it depends on changed and no point is held: the outline, the classes, the day, or what is saved.
  $effect(() => {
    if (!trying || moving || outline || gone) return;
    const area = { camera_id: start.camera_id, name: '', polygon: points.map((p) => ({ x: p.x, y: p.y })) };
    const change = itemKind === 'zone' ? { zone: { id: editing, value: { ...area, classes: [...classes] } } } : { mask: { id: editing, value: { ...area, applies_to: appliesTo } } };
    const [when, basis] = [day, current?.version ?? null];
    untrack(() => trials.ask(when, change, basis));
  });
  function hideTry() {
    trying = false;
    trials.stop();
  }

  const fieldName = (key: string) => (
    key === 'name' ? 'Name'
      : key === 'polygon' ? 'Outline'
        : key === 'classes' ? 'Looks for'
          : key === 'left_objects' ? 'Watch for left objects'
            : 'Leaves out'
  );
  const fieldWords = (key: string, field: unknown, side: 'theirs' | 'yours') => {
    if (key === 'name') return `“${String(field)}”`;
    if (key === 'polygon') return side === 'theirs' ? 'the dashed outline' : 'the solid outline';
    if (key === 'classes') {
      const codes = (field as number[] | undefined) ?? [];
      const nameOf = (code: number) => { const info = infoClasses.find((each) => each.code === code); return info ? capitalised(info.name) : code === 0 ? 'Unknown' : `class ${code}`; };
      return codes.length ? codes.map(nameOf).join(', ') : 'anything';
    }
    if (key === 'left_objects') return field ? 'on' : 'off';
    return field === 'motion' ? 'motion' : 'motion and detection';
  };

  /** The server's outline, dashed, whenever a review is open: the review says the dashed one is the server's. */
  const theirOutline = $derived(review ? review.current.value.polygon : null);
  const title = $derived(editing ? `Edit ${noun === 'zone' ? 'Zone' : 'Mask'}` : `Add ${noun === 'zone' ? 'Zone' : 'Mask'}`);
  const kindLabel = `${noun}-applies-${Math.random().toString(36).slice(2)}`;
</script>

<SettingsDialog {title} name="area-editor" wide onclose={cancel}>
  {#if $connection.down}<SheetOffline />{/if}
  <form bind:this={form} onsubmit={save} data-area-editor={itemKind}>
    <label class="field">
      <span>Name</span>
      <input type="text" bind:this={nameInput} bind:value={name} autocomplete="off" spellcheck="false" disabled={frozen}
        oninput={() => { nameTouched = true; }} aria-invalid={!!nameShown} aria-describedby={nameShown ? `${kindLabel}-name` : undefined}
        placeholder={noun === 'zone' ? 'Driveway' : 'Trees'} data-autofocus data-area-name />
    </label>
    {#if nameShown}<p class="name-problem" id="{kindLabel}-name" role="status" data-area-name-problem>{nameShown}</p>{/if}

    <div class="picture">
      <CameraStill {cameraId} disabled={cameraDisabled} whole every={10_000} empty={cameraDisabled ? 'No picture while the camera is disabled.' : 'No picture yet'}>
        <OutlineCanvas bind:this={canvas} bind:points bind:closed bind:selected bind:moving kind={itemKind} theirs={theirOutline} locked={frozen}
          saved={trying && !review ? current?.value.polygon ?? null : null} dots={trying && !review ? trialShown?.dots ?? [] : []}
          others={others.map((each) => ({ kind: each.kind, polygon: each.value.polygon }))}
          label={`The camera’s picture, to draw the ${noun} on. Enter adds a point at the cross; the arrow keys move it.`} />
      </CameraStill>
    </div>

    <p class="hint" class:bad={!!pictureProblem && !review} aria-live="polite" data-area-problem={pictureProblem ? 'yes' : 'no'} data-area-hint>
      {#if review}Your outline is solid; the dashed one is how it is now on the server.{:else if pictureProblem}{pictureProblem}{:else}{hint}{#if trialShown}{current ? ` The dashed outline is the ${noun} as saved.` : ''}{#if trialShown.dots.length}{' '}Each dot is an event from {dayName(trialShown.day, yesterday).replace('Yesterday', 'yesterday')}{noun === 'mask' ? ': red ones go, and rings might' : ''}.{/if}{/if}{/if}
    </p>

    <div class="tools" role="group" aria-label="Outline">
      {#if !closed}
        <button type="button" class="btn small" disabled={points.length < 3 || frozen} onclick={() => { closed = true; }} data-area-close>Close Outline</button>
      {/if}
      <button type="button" class="btn small" disabled={!points.length || frozen} onclick={removePoint} data-area-remove-point>Remove Point</button>
      <button type="button" class="btn small" disabled={!points.length || frozen} onclick={startOver} data-area-start-over>Start Over</button>
      {#if canTry && !trying}
        <button type="button" class="btn small" disabled={!!outline || gone || frozen} onclick={() => { trying = true; }} data-area-try>Try on Yesterday</button>
      {/if}
    </div>
    <p class="keys">Keys: Tab to a point, the arrow keys move it, Delete removes it. On the picture, the arrow keys move a cross and Enter adds a point there.</p>

    {#if itemKind === 'zone'}
      <fieldset class="classes" disabled={frozen} data-area-classes>
        <legend>Looks for</legend>
        <ClassChips data="area-class" chips={topClasses.map((each) => ({ key: String(each.code), label: each.name, pressed: classes.includes(each.code) }))}
          onpress={(key) => toggleClass(Number(key))} />
        <p class="help">{classes.length ? 'Events in this zone are named for these.' : 'None chosen: anything found here is in this zone.'} Notification rules and the events filters can name this zone.</p>
      </fieldset>
      {#if leftObjectsSupported}
        <fieldset class="left-objects" disabled={frozen}>
          <label class="switch-row">
            <span class="switch-text">
              <span class="switch-label">Watch for left objects</span>
              <span class="help" id="{kindLabel}-left-objects">Notices something left in this zone, or taken away, after it stays still for 30 seconds.</span>
            </span>
            <span class="nf-switch-hit">
              <input type="checkbox" role="switch" class="nf-switch" aria-label="Watch for left objects"
                aria-describedby="{kindLabel}-left-objects"
                checked={leftObjects}
                onchange={(event) => { if (!frozen) leftObjects = event.currentTarget.checked; }}
                data-area-left-objects />
            </span>
          </label>
        </fieldset>
      {/if}
    {:else}
      <fieldset class="field" disabled={frozen}>
        <span id={kindLabel}>Leaves out</span>
        <div class="segmented">
          <Segmented name="{kindLabel}-choice" labelledby={kindLabel} value={appliesTo} onchange={(next) => { if (!frozen) appliesTo = next; }}
            options={[{ value: 'motion', label: 'Motion' }, { value: 'motion_and_detection', label: 'Motion and detection' }]} data-area-applies />
        </div>
        <p class="help">{appliesTo === 'motion' ? 'Movement here doesn’t start an event, but people, vehicles and animals found here still count.' : 'Nothing here counts: movement, people, vehicles or animals.'}</p>
      </fieldset>
    {/if}

    {#if trying}
      <TryDay tried={itemKind} state={tried} {trials} {day} {yesterday} {timeZone} withWhat={itemKind === 'zone' ? 'with this outline' : 'with this mask'}
        waiting={outline ? itemKind === 'zone' ? 'Finish the outline to see what is in it.' : 'Finish the outline to see what goes.' : null}
        ondone={hideTry} onday={(next) => { day = next; }} onopen={(next) => { openedEvent = next; }} />
    {/if}

    {#if review}
      <div class="review" data-area-review>
        <p class="review-lead">Changed on another device while you were editing. Choose what to keep:</p>
        {#each review.rows as row (row.key)}
          <fieldset class="choice" data-review-field={row.key}>
            <legend>{fieldName(row.key)}</legend>
            <label><input type="radio" bind:group={choices[row.key]} value="theirs" /> Theirs: {fieldWords(row.key, row.theirs, 'theirs')}</label>
            <label><input type="radio" bind:group={choices[row.key]} value="yours" /> Yours: {fieldWords(row.key, row.yours, 'yours')}</label>
          </fieldset>
        {/each}
        <button type="button" class="btn" onclick={takeReview} data-review-take>Use These</button>
      </div>
    {/if}

    {#if discarding}<p class="discard" role="status" data-area-discard>Discard your changes? Cancel again to close without saving.</p>{/if}
    {#if line}<RowLine {line} onaction={(action) => {
      if (action === 'review') {
        const item = unclearItem ?? currentItem();
        unclearItem = null;
        if (item) startReview(item);
      } else if (action === 'try-again') {
        void save(undefined, true);
      }
    }} />{/if}
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="btn" onclick={cancel} data-area-cancel>Cancel</button>
      <button type="submit" class="btn main" disabled={busy || !!problem || !!outline || !!review || $connection.down} data-area-save>Save</button>
    </div>
  </form>
</SettingsDialog>

{#if openedEvent}
  <TryEvent opened={openedEvent} onclose={() => { openedEvent = null; }} />
{/if}

<style>
  form {
    display: flex;
    flex-direction: column;
    gap: var(--sw-4);
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    min-width: 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  input[type="text"] {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-body);
  }

  .picture {
    /* Room for the drawing's reach past the picture (OutlineCanvas's INSET): a handle at the edge is whole. */
    padding: 14px;
    border-radius: var(--sw-r-tile);
    /* The picture leaves room for the form around it: a tall one is narrower, never taller than this. */
    --still-max-height: 50vh;
  }

  .hint {
    min-height: 1.45em;
    margin: calc(-1 * var(--sw-2)) 0 0;
    font-size: var(--sw-size-small);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .hint.bad,
  .name-problem {
    color: var(--sw-bad);
  }

  .name-problem {
    margin: calc(-1 * var(--sw-2)) 0 0;
    font-size: var(--sw-size-small);
    line-height: 1.45;
  }

  .segmented {
    align-self: flex-start;
  }

  .tools {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-3);
  }

  .keys,
  .help,
  .discard {
    margin: 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-3);
  }

  .discard {
    color: var(--sw-slow);
  }

  .switch-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-4);
    cursor: pointer;
  }

  .switch-text {
    display: flex;
    flex-direction: column;
    gap: var(--sw-1);
    min-width: 0;
  }

  .switch-label {
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
  }

  legend {
    padding: 0;
    margin-bottom: var(--sw-2);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .review {
    display: flex;
    flex-direction: column;
    gap: var(--sw-4);
    font-size: var(--sw-size-small);
  }

  .review-lead {
    margin: 0;
    color: var(--sw-text-2);
  }

  .choice {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    padding: var(--sw-4) var(--sw-5);
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-control);
  }

  .choice legend {
    padding: 0 var(--sw-2);
  }

  .choice label {
    display: flex;
    gap: var(--sw-3);
    align-items: center;
    min-height: var(--sw-hit-pointer);
    color: var(--sw-text);
    overflow-wrap: anywhere;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
    margin-top: var(--sw-2);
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

  .btn.small {
    min-height: 30px;
    padding: 0 var(--sw-4);
    font-weight: var(--sw-weight-regular, 400);
  }

  .review .btn {
    align-self: flex-start;
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .btn.main {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  @media (pointer: coarse) {
    .btn,
    .btn.small,
    input[type="text"] {
      min-height: var(--sw-hit-touch);
    }
  }

  @media (max-width: 699px) {
    .buttons {
      flex-direction: column-reverse;
    }

    .keys {
      display: none;
    }
  }
</style>
