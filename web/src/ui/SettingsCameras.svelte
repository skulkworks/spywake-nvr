<!--
  Settings → Cameras: one row per camera in the server's order, with
  a grip to drag it (sending the whole order, `PUT /camera-order` with If-Match), a
  small picture, its name with its tags (its preset, Own recording, Own detection) linking to its page, its state in
  words as its tile says it with how it records, a problem on its own line, its state control and "Remove…"; then the
  cameras being removed, from the `removal` mirror entries,
  greyed with their progress until the removal is complete; then one line of help per state. Admins only (Frame decides). The state control, the disable confirm and the Remove dialog are
  self-contained; this section only lays them out and reports what the Remove dialog left: the toast of a removal,
  the line of a removal that got no answer, and the line of a "Disable instead". After an answer that never came, a
  row shows what the page's own read of the camera found while the mirror is behind it: its state, or the camera
  removed.
-->
<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import { get } from 'svelte/store';
  import type { CameraState } from '../lib/sw/api';
  import { itemsIn } from './mirror-items';
  import {
    moveCamera, orderAdapter, orderChange, orderLine, OrderVersions, stepCamera, type Order,
  } from './camera-order';
  import { cameraOrderFrom, orderCatalog, type CatalogCamera } from './cameras';
  import { cameraTags, cameraWebPage, camerasCount, howItRecords, listLineParts, problemLine, recordingNow } from './settings/camera-facts';
  import CameraStill from './settings/CameraStill.svelte';
  import { useSettings } from './settings/context';
  import { ItemWriter, type Baseline } from './settings/engine';
  import type { RowLine as Line } from './settings/lines';
  import { mirrorValues, recordingMirror } from './settings/recording-data';
  import RowLine from './settings/RowLine.svelte';
  import { usePage, type Scope } from './settings/scope';
  import SettingsGroup from './settings/SettingsGroup.svelte';
  import CameraStateControl from './CameraStateControl.svelte';
  import { plainEscape } from './keys';
  import RemoveCameraDialog from './RemoveCameraDialog.svelte';
  import { owner } from './owner';
  import { useSession } from './session-context';
  import {
    CAMERAS_LEAD, NO_CAMERAS, REMOVAL_UNCONFIRMED, REMOVING_LINE, STATE_HELP, STATE_NAMES, cameraRead, progressLines, rowState,
    stateWords, type RemoveResult,
  } from './settings-cameras';

  /** How often the state in words is worked out again (its durations), and a camera read again after no answer. */
  const CLOCK_MS = 1_000;
  const READ_AGAIN_MS = 2_000;
  /** How long a removal's toast stays. */
  const TOAST_MS = 8_000;

  const ORDER_FOOTNOTE = 'This order is used by the grid on devices that haven’t arranged their own, the camera list and Events, for everyone; each person sees only the cameras they may.';

  /** `framed`: inside the Settings screen, whose page title names the section, so the list has no heading of its own. */
  let { framed = false }: { framed?: boolean } = $props();

  const session = useSession();
  /** What a removal sent from the Remove dialog belongs to: this sign-in and this page. */
  const bind = owner(session);
  const { recorder, catalog, health, removals, cameraVersions: versions, entries, footage, connection, access } = session;
  /** Background reads wait while the connection is down or access is being checked. */
  const eligible = $derived(!$connection.down && $access === 'current');
  const settings = useSettings();
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');

  let now = $state(Date.now());
  const clock = setInterval(() => { now = Date.now(); }, CLOCK_MS);
  onDestroy(() => clearInterval(clock));

  /** The page's own reads of cameras, kept while the mirror is behind them; and the cameras a read found removed. */
  let reads = $state.raw<ReadonlyMap<string, { readonly state: CameraState; readonly version: number }>>(new Map());
  let readRemoved = $state.raw<ReadonlySet<string>>(new Set());
  function noteRead(id: string, read: { readonly state: CameraState; readonly version: number }) {
    reads = new Map(reads).set(id, read);
  }
  /**
   * A drag under way: the camera, its pointer, the order it started from and the order it shows now, with the writer's
   * baseline taken at pointer-down and the cameras listed then.
   */
  let drag = $state.raw<{
    readonly id: string; readonly pointer: number; readonly from: readonly string[]; readonly preview: readonly string[];
    readonly base: Baseline<Order>; readonly cameras: string;
  } | null>(null);
  /** The mirror's order version the drag knows of: the one at pointer-down, or the echo of this page's own write since. */
  let dragMirror: number | null = null;
  /** The order a move sent, shown until the mirror's order changes (or the write fails). */
  let pending = $state.raw<readonly string[] | null>(null);
  let pendingFrom: number | null = null;
  let moves = 0;
  let orderMessage = $state.raw<Line | null>(null);
  const shownOrder = $derived(drag?.preview ?? pending);

  // The order shown: the catalog's (the server's), or while a drag is under way or its write is out, the new one.
  const ordered = $derived(shownOrder ? orderCatalog($catalog ?? [], shownOrder) : ($catalog ?? []));
  const cameras = $derived(ordered.map((camera) => {
    const state = rowState({ state: camera.state, version: $versions.get(camera.id) }, reads.get(camera.id));
    return state === camera.state ? camera : { ...camera, state };
  }));
  const listed = $derived(new Set(cameras.map((camera) => camera.id)));
  /** The cameras being removed: no longer in the catalog, kept here until their removal is complete. */
  const removing = $derived([...$removals].filter(([id]) => !listed.has(id)).map(([id, removal]) => ({ id, removal })));

  let removingCamera = $state.raw<Pick<CatalogCamera, 'id' | 'name'> | null>(null);
  /** A line under a row the Remove dialog left: a removal with no answer, or a "Disable instead" that did not go through. */
  let lines = $state.raw<ReadonlyMap<string, { readonly kind: 'removal-unconfirmed' | 'disable' | 'refused'; readonly text: string; readonly version: number | undefined }>>(new Map());
  let toast = $state<string | null>(null);
  let toastTimer: ReturnType<typeof setTimeout> | undefined;
  onDestroy(() => clearTimeout(toastTimer));

  function setLine(id: string, line: { readonly kind: 'removal-unconfirmed' | 'disable' | 'refused'; readonly text: string } | null) {
    const next = new Map(lines);
    if (line) next.set(id, { ...line, version: $versions.get(id) });
    else next.delete(id);
    lines = next;
  }

  function showToast(text: string) {
    clearTimeout(toastTimer);
    toast = text;
    toastTimer = setTimeout(() => { toast = null; }, TOAST_MS);
  }

  function removed(camera: Pick<CatalogCamera, 'id' | 'name'>, result: RemoveResult | null) {
    removingCamera = null;
    if (result) report(camera, result);
  }

  /** What the Remove dialog left in the camera's row, also for a request that answered after it was dismissed. */
  function report(camera: Pick<CatalogCamera, 'id' | 'name'>, result: RemoveResult) {
    if (result.kind === 'removed') {
      setLine(camera.id, null);
      showToast(result.toast);
    } else if (result.kind === 'unconfirmed') {
      setLine(camera.id, { kind: 'removal-unconfirmed', text: REMOVAL_UNCONFIRMED });
    } else if (result.kind === 'refused') {
      setLine(camera.id, { kind: 'refused', text: result.line });
    } else if (result.outcome.kind === 'done' || result.outcome.kind === 'forbidden') {
      setLine(camera.id, null);
    } else {
      setLine(camera.id, { kind: 'disable', text: result.outcome.line });
    }
  }

  // A line goes when the camera is read again: a removal entry for it, its version changed, or it left the catalog. A
  // read of the page's own is let go once the mirror has caught up with it.
  $effect(() => {
    const current = $versions;
    const gone = $removals;
    const present = listed;
    untrack(() => {
      const caughtUp = [...reads].filter(([id, read]) => !present.has(id) || (current.get(id) ?? -1) >= read.version);
      if (caughtUp.length) reads = new Map([...reads].filter(([id]) => !caughtUp.some(([done]) => done === id)));
      const settled = [...readRemoved].filter((id) => !present.has(id) || gone.has(id));
      if (settled.length) readRemoved = new Set([...readRemoved].filter((id) => !settled.includes(id)));
      if (!lines.size) return;
      const next = new Map([...lines].filter(([id, line]) =>
        line.kind !== 'removal-unconfirmed'
          ? present.has(id) && current.get(id) === line.version
          : present.has(id) && !gone.has(id) && current.get(id) === line.version));
      if (next.size !== lines.size) lines = next;
    });
  });
  // ...or the page's next read of it once the server answers: it is then shown as it is. A 404
  // shows the row removed; a camera still there shows as read. A 503, another refusal or no answer is no read: the
  // line stays and the camera is asked for again.
  $effect(() => {
    const waiting = [...lines].filter(([, line]) => line.kind === 'removal-unconfirmed').map(([id]) => id);
    if (!waiting.length || !eligible) return;
    const bound = bind();
    const abort = new AbortController();
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const readAgain = async () => {
      if (stopped || !bound()) return;
      const answers = await Promise.all(waiting.map(async (id) => ({ id, found: cameraRead(await session.client.camera(id, abort.signal).catch(() => null)) })));
      if (stopped || !bound()) return;
      const read = answers.filter(({ found }) => found.kind !== 'again');
      for (const { id, found } of read) {
        if (found.kind === 'read') noteRead(id, found);
        else readRemoved = new Set(readRemoved).add(id);
      }
      if (read.length) lines = new Map([...lines].filter(([id]) => !read.some((each) => each.id === id)));
      if (read.length < waiting.length) timer = setTimeout(readAgain, READ_AGAIN_MS);
    };
    timer = setTimeout(readAgain, READ_AGAIN_MS);
    return () => {
      stopped = true;
      abort.abort();
      clearTimeout(timer);
    };
  });
  // --- What each row says ------------------------------------------------------------------

  /** The admin mirror's items this list reads: each camera's own settings, the presets, the defaults, analysis overrides. */
  const items = $derived({ ...mirrorValues(recordingMirror($entries)), analysis: itemsIn($entries, 'camera_analysis') });

  function facts(camera: CatalogCamera) {
    const item = items.cameras.get(camera.id);
    const preset = item?.template_id ? items.presets.get(item.template_id) : undefined;
    const record = item ? howItRecords(item, preset, items.defaults ?? undefined) : null;
    return {
      tags: item ? cameraTags(item, items.presets, items.analysis.get(camera.id)?.value) : [],
      parts: listLineParts(camera.state, recordingNow($footage === null ? null : $footage.get(camera.id)), record),
      problem: problemLine(camera.state, $health.get(camera.id), now, timeZone),
      webPage: cameraWebPage(item),
    };
  }

  // --- The order ---------------------------------------------------------------------

  const orderItem = $derived(cameraOrderFrom($entries));
  /** Whether cameras can be dragged: the server's order has arrived. */
  const orderable = $derived(orderItem !== null);

  const orderVersions = new OrderVersions();
  // The list owns the move's progress and unsent work. A late refusal goes to the Settings notice.
  const list = usePage();
  let orderWriter: ItemWriter<Order> | null = null;
  let orderScope: Scope | null = null;
  const mirroredOrder = () => cameraOrderFrom(get(entries));
  /** The order's writer, made again when the scope it belonged to ended (a new sign-in, access checked again). */
  function writer(): ItemWriter<Order> {
    const scope = list.current();
    if (!orderWriter || scope !== orderScope) {
      orderWriter = new ItemWriter(orderAdapter(session.client, orderVersions, mirroredOrder), scope.context(settings.engine));
      orderScope = scope;
    }
    const mirrored = mirroredOrder();
    if (mirrored) orderWriter.observe(orderVersions.fromMirror(mirrored.version, mirrored.ids));
    return orderWriter;
  }
  $effect(() => {
    const item = orderItem;
    if (item && orderWriter) untrack(() => orderWriter?.observe(orderVersions.fromMirror(item.version, item.ids)));
  });

  // The mirror's order changed since the move was sent: the catalog shows the server's order from here.
  $effect(() => {
    const version = orderItem?.version ?? null;
    untrack(() => {
      if (pending && version !== pendingFrom) pending = null;
    });
  });

  /** The cameras in the catalog, as one key: an add or a removal changes it. */
  const catalogKey = (list: readonly { readonly id: string }[] | null) => (list ?? []).map((camera) => camera.id).sort().join(' ');
  const sameList = (a: readonly string[], b: readonly string[]) => a.length === b.length && a.every((id, index) => id === b[index]);

  // The mirror delivered another order, or a camera was added or removed, while a drag was under way: the drag is stale.
  // Its preview goes, the list shows the order now and nothing is sent. The echo of this page's own write (the order the
  // drag started from) is no change.
  $effect(() => {
    const item = orderItem;
    const listedNow = catalogKey($catalog);
    untrack(() => {
      if (!drag) return;
      const order = item ? !(item.version !== dragMirror && !sameList(item.ids, drag.from)) : true;
      if (order && listedNow === drag.cameras) {
        dragMirror = item?.version ?? null;
        return;
      }
      const name = cameras.find((camera) => camera.id === drag?.id)?.name ?? 'the camera';
      cancelDrag();
      orderMessage = { tone: 'slow', text: `The cameras or their order changed on another device during the drag, so ${name} wasn’t moved. This is the order now.` };
    });
  });

  /** The whole order as this list knows it now: what is out applied to the server's. */
  function fullOrder(): readonly string[] {
    return writer().shown?.value.camera_ids ?? orderItem?.ids ?? [];
  }

  /** The cameras the list shows that can move: every row but one being removed. */
  const movable = () => cameras.filter((camera) => !readRemoved.has(camera.id)).map((camera) => camera.id);

  /** Sends `next`, the whole list of `base` with one camera moved (`base`: taken at pointer-down, or now for a key). */
  async function sendOrder(camera: Pick<CatalogCamera, 'id' | 'name'>, next: readonly string[], base?: Baseline<Order>) {
    const orders = writer();
    if (!orders.item || !settings.canWrite()) return;
    const baseline = base ?? orders.begin();
    const seq = ++moves;
    pending = next;
    pendingFrom = orderItem?.version ?? null;
    orderMessage = null;
    const outcome = await orders.save(baseline, orderChange(next));
    if (outcome.kind === 'saved') {
      if (seq === moves && pending && pendingFrom === (orderItem?.version ?? null)) pending = outcome.item.value.camera_ids;
      return;
    }
    if (seq === moves) {
      // A real 412: the order reconciliation read is shown until the mirror's order changes.
      const current = outcome.kind === 'conflict' || outcome.kind === 'review' ? outcome.current : null;
      pending = current ? current.value.camera_ids : null;
      pendingFrom = orderItem?.version ?? null;
    }
    orderMessage = orderLine(outcome, camera.name);
  }

  function gripFor(id: string): HTMLElement | null {
    return document.querySelector<HTMLElement>(`[data-camera-grip="${CSS.escape(id)}"]`);
  }

  function startDrag(event: PointerEvent, camera: CatalogCamera) {
    if (!orderable || drag || event.button !== 0 || !settings.canWrite()) return;
    const orders = writer();
    if (!orders.item) return;
    event.preventDefault();
    const base = orders.begin();
    const from = fullOrder();
    dragMirror = orderItem?.version ?? null;
    orderMessage = null;
    drag = { id: camera.id, pointer: event.pointerId, from, preview: from, base, cameras: catalogKey($catalog) };
    // The pointer is followed on the window, not by capture on the grip: the preview moves the row's node, which would
    // drop a capture, and the release would then land beside the grip and be lost.
    const grip = event.currentTarget as HTMLElement;
    const pointer = event.pointerId;
    const move = (each: PointerEvent) => {
      if (each.pointerId !== pointer) return;
      // The button came up where the page couldn't hear it (outside the window): the drag is over, and nothing is sent.
      if (each.buttons === 0) cancelDrag();
      else moveDrag(each, grip);
    };
    const up = (each: PointerEvent) => {
      if (each.pointerId === pointer) endDrag(camera);
    };
    const cancelled = (each: PointerEvent) => {
      if (each.pointerId === pointer) cancelDrag();
    };
    const key = (each: KeyboardEvent) => {
      if (each.key !== 'Escape') return;
      // Esc ends the drag alone: Settings doesn't also go back. Only Esc alone: one with a modifier, a held
      // key's repeat or one while composing leaves the drag, and is still the drag's.
      each.preventDefault();
      each.stopPropagation();
      if (plainEscape(each)) cancelDrag();
    };
    stopFollowing();
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    window.addEventListener('pointercancel', cancelled);
    window.addEventListener('keydown', key, true);
    window.addEventListener('blur', cancelDrag);
    stopFollowing = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', cancelled);
      window.removeEventListener('keydown', key, true);
      window.removeEventListener('blur', cancelDrag);
      stopFollowing = () => {};
    };
  }

  /** Stops following the drag's pointer and keys on the window. */
  let stopFollowing = () => {};

  /**
   * The one way a drag ends without sending: Esc, the window losing focus, `pointercancel`, a
   * pointer back with no button down, a stale drag, and the list going (a sign-out takes the page with it). The
   * preview goes, edge scrolling stops, the window's listeners go, and nothing is sent.
   */
  function cancelDrag() {
    stopFollowing();
    drag = null;
    edge = null;
    cancelAnimationFrame(edgeFrame);
    edgeFrame = 0;
  }
  onDestroy(cancelDrag);

  function moveDrag(event: PointerEvent, grip: HTMLElement) {
    if (!drag) return;
    place(event.clientY);
    // A finger can't push the list past the screen's edge: near its top or bottom edge the list scrolls.
    if (event.pointerType !== 'mouse') {
      edge = { y: event.clientY, from: grip };
      if (!edgeFrame) edgeFrame = requestAnimationFrame(edgeScroll);
    }
  }

  /** How close to the scrolling area's top or bottom a finger starts it scrolling, and how far each frame moves it. */
  const EDGE_PX = 56;
  const EDGE_STEP_PX = 12;
  let edge: { readonly y: number; readonly from: HTMLElement } | null = null;
  let edgeFrame = 0;

  /** The nearest element around `from` that scrolls vertically, or the page. */
  function scroller(from: HTMLElement): { readonly element: Element; readonly top: number; readonly bottom: number } {
    for (let element = from.parentElement; element; element = element.parentElement) {
      if (/(auto|scroll)/.test(getComputedStyle(element).overflowY) && element.scrollHeight > element.clientHeight) {
        const box = element.getBoundingClientRect();
        return { element, top: Math.max(0, box.top), bottom: Math.min(window.innerHeight, box.bottom) };
      }
    }
    return { element: document.scrollingElement ?? document.documentElement, top: 0, bottom: window.innerHeight };
  }

  function edgeScroll() {
    edgeFrame = 0;
    if (!drag || !edge) return;
    const { element, top, bottom } = scroller(edge.from);
    const by = edge.y < top + EDGE_PX ? -EDGE_STEP_PX : edge.y > bottom - EDGE_PX ? EDGE_STEP_PX : 0;
    if (!by) return;
    const was = element.scrollTop;
    element.scrollTop = was + by;
    if (element.scrollTop === was) return;
    place(edge.y);
    edgeFrame = requestAnimationFrame(edgeScroll);
  }

  /** The drag's preview for a pointer at `clientY`. */
  function place(clientY: number) {
    if (!drag) return;
    const shown = movable();
    // The new place: after every other row whose middle is above the pointer.
    let to = 0;
    for (const id of shown) {
      if (id === drag.id) continue;
      const row = document.querySelector(`[data-settings-camera="${CSS.escape(id)}"]`);
      if (!row) continue;
      const box = row.getBoundingClientRect();
      if (box.top + box.height / 2 < clientY) to++;
    }
    const preview = moveCamera(drag.from, shown, drag.id, to);
    if (preview.some((id, index) => id !== drag?.preview[index])) drag = { ...drag, preview };
  }

  /** The release: the drag ends, and a changed order is sent from the drag's baseline. */
  function endDrag(camera: CatalogCamera) {
    if (!drag) return;
    const { from, preview, base } = drag;
    cancelDrag();
    if (preview.some((id, index) => id !== from[index])) void sendOrder(camera, preview, base);
  }

  // ↑ and ↓ on the grip move the camera one place; the focus stays on its grip.
  function gripKey(event: KeyboardEvent, camera: CatalogCamera) {
    if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
    // Unmodified, not while composing; and once per press, as Arrange moves a camera (each move is a save).
    if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.isComposing) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.repeat) return;
    if (!orderable || drag || !settings.canWrite()) return;
    const from = fullOrder();
    const next = stepCamera(from, movable(), camera.id, event.key === 'ArrowUp' ? -1 : 1);
    if (!next.some((id, index) => id !== from[index])) return;
    void sendOrder(camera, next);
    void tick().then(() => gripFor(camera.id)?.focus());
  }
</script>

<section class="cameras" class:framed aria-labelledby={framed ? undefined : 'settings-cameras'} aria-label={framed ? 'Cameras' : undefined} data-settings-section="cameras">
  {#if !framed}<h2 id="settings-cameras">Cameras</h2>{/if}
  <p class="note" data-cameras-lead>{#if $catalog}{`${camerasCount(cameras.length)}. `}{/if}{CAMERAS_LEAD}</p>
  {#if !cameras.length && !removing.length}
    <p class="empty" data-cameras-empty>{NO_CAMERAS} Add Cameras… finds cameras on this network.</p>
  {:else}
    <SettingsGroup title="All cameras" name="cameras" footnote={orderable ? ORDER_FOOTNOTE : undefined}>
      {#snippet action()}{#if orderable}<span class="hint" id="cameras-order-help" data-settings-row="order">Drag to set the order</span>{/if}{/snippet}
      <ul class="list" data-settings-row="remove" data-camera-list>
        {#each cameras as camera (camera.id)}
          {@const line = lines.get(camera.id)}
          {#if readRemoved.has(camera.id)}
            <!-- Read as removed while the mirror is behind: shown as removed until its removal entry arrives. -->
            <li class="row removing" data-settings-camera={camera.id} data-removing>
              <div class="main">
                {#if orderable}<span class="grip-space"></span>{/if}
                <span class="thumb"><CameraStill cameraId={camera.id} disabled empty="" /></span>
                <span class="text">
                  <span class="name">{camera.name}</span>
                </span>
              </div>
              <ul class="progress" data-removal-lines>
                <li data-removal-line>{REMOVING_LINE}</li>
              </ul>
            </li>
          {:else}
            {@const about = facts(camera)}
            <li class="row" class:dragging={drag?.id === camera.id} data-settings-camera={camera.id} data-state={camera.state}>
              <div class="main">
                {#if orderable}
                  <button type="button" class="grip" data-camera-grip={camera.id} aria-label="Move {camera.name}" aria-describedby="cameras-order-help"
                    onpointerdown={(event) => startDrag(event, camera)}
                    onkeydown={(event) => gripKey(event, camera)}>
                    <svg viewBox="0 0 20 20" aria-hidden="true"><circle cx="7.5" cy="5" r="1.3" /><circle cx="12.5" cy="5" r="1.3" /><circle cx="7.5" cy="10" r="1.3" /><circle cx="12.5" cy="10" r="1.3" /><circle cx="7.5" cy="15" r="1.3" /><circle cx="12.5" cy="15" r="1.3" /></svg>
                  </button>
                {/if}
                <a class="thumb" href="/settings/cameras/{camera.id}" tabindex="-1" aria-hidden="true"><CameraStill cameraId={camera.id} disabled={camera.state === 'disabled'} every={10_000} /></a>
                <span class="text">
                  <span class="title">
                    <a class="name sw-link" href="/settings/cameras/{camera.id}" data-camera-link>{camera.name}</a>
                    {#each about.tags as tag (tag.kind)}<span class="tag" class:own={tag.kind !== 'preset'} data-camera-tag={tag.kind}>{tag.text}</span>{/each}
                  </span>
                  <span class="words"><span data-state-words>{stateWords(camera.state, $health.get(camera.id), now, timeZone)}</span>{#each about.parts as part (part)}<span data-camera-fact>{` · ${part}`}</span>{/each}</span>
                  {#if about.webPage}<span class="web"><a class="web-link sw-link" href={about.webPage} target="_blank" rel="noopener noreferrer" aria-label="{camera.name}’s web page" data-camera-web-page="list">Camera’s Web Page</a></span>{/if}
                  {#if about.problem}<span class="problem" data-camera-problem>{about.problem}</span>{/if}
                </span>
                <span class="controls">
                  <CameraStateControl {camera} read={reads.get(camera.id)} onread={(read) => noteRead(camera.id, read)} />
                  <button type="button" class="btn" data-remove-camera onclick={() => { removingCamera = camera; }}>Remove…</button>
                  <a class="chevron" href="/settings/cameras/{camera.id}" aria-label="{camera.name}: its settings">
                    <svg viewBox="0 0 20 20" aria-hidden="true"><path d="M8 5l5 5-5 5" /></svg>
                  </a>
                </span>
              </div>
              {#if line}
                <p class="line" role="status" data-row-line={line.kind}>{line.text}</p>
              {/if}
            </li>
          {/if}
        {/each}
        {#each removing as { id, removal } (id)}
          <li class="row removing" data-settings-camera={id} data-removing>
            <div class="main">
              {#if orderable}<span class="grip-space"></span>{/if}
              <span class="thumb"><CameraStill cameraId={id} disabled empty="" /></span>
              <span class="text">
                <span class="name">{removal.name}</span>
              </span>
            </div>
            <ul class="progress" data-removal-lines>
              {#each progressLines(removal) as text (text)}
                <li data-removal-line>{text}</li>
              {/each}
            </ul>
          </li>
        {/each}
      </ul>
    </SettingsGroup>
    {#if orderMessage}<div class="order-line" data-order-line><RowLine line={orderMessage} /></div>{/if}
    <dl class="help" data-state-help data-settings-row="states">
      {#each Object.entries(STATE_HELP) as [state, text] (state)}
        <div>
          <dt>{STATE_NAMES[state as keyof typeof STATE_NAMES]}</dt>
          <dd>{text}</dd>
        </div>
      {/each}
    </dl>
  {/if}
  <div class="toast-said" role="status" data-cameras-toast>{toast ?? ''}</div>
  {#if toast}
    <div class="toast" data-cameras-toast-shown>
      <span>{toast}</span>
      <button type="button" class="btn quiet" aria-label="Dismiss" onclick={() => { toast = null; }}>
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M5.5 5.5l9 9M14.5 5.5l-9 9" /></svg>
      </button>
    </div>
  {/if}
</section>

{#if removingCamera}
  {@const camera = removingCamera}
  <RemoveCameraDialog {camera} {bind} onclose={(result) => removed(camera, result)} onresult={(result) => report(camera, result)} />
{/if}

<style>
  .cameras {
    width: min(100%, 640px);
    margin-top: var(--sw-6);
    text-align: left;
  }

  .cameras.framed {
    width: 100%;
    margin-top: var(--sw-5);
  }

  h2 {
    margin: 0;
    font-size: var(--sw-size-body);
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text);
  }

  .note,
  .empty {
    margin: var(--sw-1) 0 var(--sw-5);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .empty {
    font-size: var(--sw-size-body);
  }

  .list {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .row {
    padding: var(--sw-4) var(--sw-6);
    background: var(--sw-chrome);
  }

  .row + .row {
    border-top: 1px solid var(--sw-hairline);
  }

  .row.dragging {
    position: relative;
    z-index: 1;
    background: var(--sw-raised);
    box-shadow: var(--sw-shadow-panel);
  }

  .main {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-3) var(--sw-5);
    min-height: var(--sw-hit-pointer);
  }

  .grip,
  .grip-space {
    flex: none;
    width: 24px;
    align-self: stretch;
  }

  .grip {
    display: flex;
    align-items: center;
    justify-content: center;
    margin: calc(-1 * var(--sw-2)) 0;
    padding: 0;
    border: 0;
    border-radius: 6px;
    background: none;
    color: var(--sw-text-3);
    cursor: grab;
    touch-action: none;
  }

  .grip:is(:hover, :focus-visible),
  .dragging .grip {
    color: var(--sw-text);
  }

  .dragging .grip {
    cursor: grabbing;
  }

  .grip svg {
    width: 16px;
    height: 16px;
    fill: currentColor;
  }

  .thumb {
    flex: none;
    width: 96px;
    border-radius: 6px;
  }

  .text {
    flex: 1;
    min-width: 12em;
  }

  .controls {
    display: flex;
    flex: none;
    align-items: center;
    gap: var(--sw-3);
    margin-left: auto;
  }

  .title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-2) var(--sw-3);
  }

  .name {
    color: var(--sw-text);
    text-decoration: none;
    font-weight: var(--sw-weight-medium);
  }

  .tag {
    padding: 1px 6px;
    border-radius: 4px;
    box-shadow: inset 0 0 0 1px var(--sw-hairline-strong);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--sw-text-2);
  }

  .tag.own {
    color: var(--sw-accent);
    box-shadow: inset 0 0 0 1px rgba(255, 116, 0, 0.5);
  }

  .words {
    display: block;
    margin-top: 2px;
  }

  .web {
    display: block;
    margin-top: 2px;
    font-size: var(--sw-size-caption);
  }

  .web-link {
    color: var(--sw-accent);
    text-decoration: none;
  }

  /* Finger-sized on a phone, like the grip and chevron. */
  @media (max-width: 699px), (pointer: coarse) {
    .web {
      margin-top: 0;
    }

    .web-link {
      display: inline-flex;
      align-items: center;
      min-height: var(--sw-hit-touch);
    }
  }

  .problem {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    color: var(--sw-slow);
  }

  .chevron {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    border-radius: 6px;
    min-height: var(--sw-hit-pointer);
    color: var(--sw-text-3);
  }

  .chevron:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .chevron svg {
    width: 16px;
    height: 16px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .hint {
    color: var(--sw-text-3);
  }

  .order-line {
    margin: 0 var(--sw-2);
  }

  .removing .name {
    color: var(--sw-text-3);
  }

  .line {
    margin: var(--sw-2) 0 0;
  }

  .progress {
    margin: var(--sw-2) 0 0;
    padding: 0;
    list-style: none;
  }

  .help {
    margin: var(--sw-5) 0 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .help div {
    margin-top: var(--sw-2);
  }

  .help dt {
    display: inline;
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text);
  }

  .help dt::after {
    content: ': ';
  }

  .help dd {
    display: inline;
    margin: 0;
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
    cursor: pointer;
    touch-action: manipulation;
  }

  .btn.quiet {
    border: 0;
    background: none;
    padding: 0 var(--sw-2);
  }

  .ic {
    width: 16px;
    height: 16px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
  }

  @media (max-width: 699px) {
    .row {
      padding: var(--sw-4);
    }

    .thumb {
      width: 64px;
    }

    .controls {
      width: 100%;
      justify-content: flex-end;
    }
  }

  @media (pointer: coarse) {
    .main,
    .btn {
      min-height: var(--sw-hit-touch);
    }
  }

  /* On a phone the grip and the chevron are finger-sized. */
  @media (max-width: 699px), (pointer: coarse) {
    .grip,
    .grip-space {
      width: var(--sw-hit-touch);
    }

    .grip {
      min-height: var(--sw-hit-touch);
      margin: 0;
    }

    .chevron {
      width: var(--sw-hit-touch);
      min-height: var(--sw-hit-touch);
    }
  }

  .toast {
    position: fixed;
    left: 50%;
    bottom: max(var(--sw-6), env(safe-area-inset-bottom));
    transform: translateX(-50%);
    z-index: 20;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    max-width: min(92vw, 560px);
    padding: var(--sw-3) var(--sw-3) var(--sw-3) var(--sw-6);
    border-radius: var(--sw-r-card);
    background: var(--sw-raised);
    color: var(--sw-text);
    font-size: var(--sw-size-caption);
    box-shadow: var(--sw-shadow-panel);
  }

  .toast-said {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
  }
</style>
