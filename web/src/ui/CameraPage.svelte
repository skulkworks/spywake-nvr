<!--
  The page at `/camera/:id`: the camera view, or, for a Disabled camera, the disabled
  page, or, for a camera that left the catalog while the page was open, "‹Name› was removed" or, for a viewer whose
  access to it was taken away, "You no longer have access to this camera". It follows the catalog (camera-page.ts):
  - disabled while the view is open: the time of the picture on screen goes into the address as `t` (away from live;
    a selected `ev` stays), then the disabled page shows "‹Name› was disabled";
  - active again: the camera view is made again from the address it now holds, as a link would open it (`t`, else
    `ev` at its start, else live; the panel as the address says), except that an event still selected opens at the
    picture it showed, playing or paused as it was;
  - removed: `t` and `ev` leave the address, and the page says it was removed, or that the access was taken away.
  A cold link to a Disabled camera shows the disabled page ("is disabled"); one to an unknown camera is the view's own
  "This camera isn't on this server", and a cold event link (`ev`) to one says "This event isn't available".
-->
<script lang="ts">
  import { toggleFullScreen } from './keys';
  import { untrack } from 'svelte';
  import { EventLookup, LOOKUP_IDLE, type LookupState } from './event-lookup';
  import CameraScreen from './CameraScreen.svelte';
  import CameraSwitcher from './CameraSwitcher.svelte';
  import CameraTitleBar from './CameraTitleBar.svelte';
  import CameraTools from './CameraTools.svelte';
  import { titleBarFor } from './camera-panel';
  import EventSnapshot from './EventSnapshot.svelte';
  import { previousScreen } from './camera-history';
  import { eventInRoute } from './camera-event-route';
  import { cameraLists, type CameraLists } from './camera-list';
  import {
    addressOnDisable, addressOnRemove, disabledPageText, EVENT_NOT_HERE, eventLinkMissing, followCamera, gonePageText, MAKE_ACTIVE, mayPlayBack, PAGE_START, SEE_EVENTS,
    type PageFollow,
  } from './camera-page';
  import { backAction, backTarget, cameraForNumberKey, gridOrder, keyAction, leaveOnce } from './camera-screen';
  import { lastGridOrder } from './grid-drawn';
  import { cameraAddress, gridKeyAllowed, parseSaved, readSavedLayout } from './grid-screen';
  import { realClock } from './grid-pictures';
  import { currentRoute, replace, subscribeRoute } from './router';
  import { useSession } from './session-context';
  import type { PlainMotionSetting } from './timeline/events';
  import { HIDDEN_MOTION_NOTE, hiddenMotionNoted } from './viewing-rules';

  // `plainMotion`: the server's Viewing setting, handed on to the camera view.
  let { id, plainMotion }: { id: string; plainMotion: PlainMotionSetting } = $props();
  const cameraId = untrack(() => id);

  const session = useSession();
  const recorder = session.recorder;
  const catalog = session.catalog;
  const sessionEvents = session.events;
  const grants = session.grants;

  let page = $state.raw<PageFollow>(PAGE_START);
  // Each time the camera view is made again (the camera active again), a new one.
  let made = $state(0);
  let view = $state<ReturnType<typeof CameraScreen> | undefined>();
  // Where the view was when the camera was disabled, for the view made again when it is active: the event selected (if
  // any), the time of the picture on screen and whether it was playing.
  let held: { readonly eventId: string | null; readonly atUs: number; readonly playing: boolean } | null = null;
  let resume = $state.raw<{ readonly eventId: string; readonly atUs: number; readonly playing: boolean } | null>(null);

  const camera = $derived(($catalog ?? []).find((entry) => entry.id === cameraId));

  // Follows the catalog. The view is still there when a disable is seen, so the time on screen is read from it before
  // the disabled page takes its place.
  $effect(() => {
    const loaded = $catalog !== null;
    const entry = camera;
    untrack(() => {
      const { page: next, change } = followCamera(page, loaded, entry);
      if (change === 'disabled') {
        const place = view?.placeOnScreen() ?? null;
        const route = currentRoute();
        held = place === null ? null : { eventId: eventInRoute(route, cameraId), atUs: Math.round(place.atUs), playing: place.playing };
        const address = addressOnDisable(route, cameraId, place?.atUs ?? null);
        if (address !== null) replace(address);
      } else if (change === 'removed') {
        held = null;
        const address = addressOnRemove(currentRoute(), cameraId);
        if (address !== null) replace(address);
      } else if (change === 'enabled') {
        // The event still selected opens at the time held, playing or paused as it was.
        const eventId = eventInRoute(currentRoute(), cameraId);
        resume = held && held.eventId !== null && held.eventId === eventId ? { eventId, atUs: held.atUs, playing: held.playing } : null;
        held = null;
        made++;
      }
      if (next !== page) page = next;
    });
  });

  const signedIn = $derived($session.phase === 'signed-in');
  const admin = $derived($recorder?.session.role === 'admin');
  const playback = $derived(mayPlayBack($recorder?.session ?? null, cameraId));
  const name = $derived(page.name ?? camera?.name ?? 'This camera');
  const text = $derived(disabledPageText({ cameraId, name, changed: page.changed, admin, playback }));
  const gone = $derived(gonePageText(name, cameraId, $grants.ready, $recorder?.session ?? null));

  // The event the address names (`ev`), looked up for the disabled page only.
  let route = $state(currentRoute());
  $effect(() => subscribeRoute((next) => { route = next; }));
  const wantedEvent = $derived(page.mode === 'disabled' ? eventInRoute(route, cameraId) : null);
  // The event the page was opened at: the camera view takes `ev` out of the address once it finds no such event, which
  // can be before the catalog shows the camera missing.
  const openedAtEvent = untrack(() => eventInRoute(currentRoute(), cameraId));
  const eventMissing = $derived(eventLinkMissing({ loaded: $catalog !== null, inCatalog: camera !== undefined, page, event: openedAtEvent }));
  let lookupState = $state.raw<LookupState>(LOOKUP_IDLE);
  // State, so the event is asked for whichever comes last: the address's event or the lookup (the session's events can
  // arrive after the page has turned disabled).
  let lookup = $state.raw<EventLookup | null>(null);
  $effect(() => {
    if (page.mode !== 'disabled' || !$sessionEvents) return;
    const made = new EventLookup({
      fetch: (id, signal) => session.client.incident(id, signal),
      clock: realClock,
      accept: (item) => item.camera_id === cameraId,
      onChange: (state) => { lookupState = state; },
    });
    lookup = made;
    return () => {
      made.dispose();
      if (lookup === made) lookup = null;
      lookupState = LOOKUP_IDLE;
    };
  });
  $effect(() => { lookup?.want(wantedEvent); });
  const lookupKind = $derived(
    wantedEvent === null ? 'idle' as const
      : lookupState.kind === 'found' && lookupState.id === wantedEvent ? 'found' as const
      : lookupState.kind === 'missing' && lookupState.id === wantedEvent ? 'missing' as const
      : 'loading' as const,
  );
  const foundItem = $derived(lookupState.kind === 'found' && lookupState.id === wantedEvent ? lookupState.item : null);

  // Back, as the camera view's: one step back to the grid or Events when that was the page before, else the grid.
  const back = backTarget(previousScreen());
  const goBack = leaveOnce(() => {
    if (backAction(previousScreen()) === 'history-back') history.back();
    else replace('/');
  });
  function onBackClick(event: MouseEvent) {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    goBack();
  }

  // The camera list's name button: C, or a click, opens the list; a pick opens that camera live in place of this page.
  let switcher = $state<ReturnType<typeof CameraSwitcher> | null>(null);
  let switcherOpen = $state(false);
  function savedLayout() {
    const value = $recorder;
    return value ? parseSaved(readSavedLayout(() => localStorage, value.info.id, value.session.user_id)) : null;
  }
  function listsNow(): CameraLists {
    const cameras = $catalog ?? [];
    return cameraLists(cameras, gridOrder(cameras, savedLayout(), window.innerWidth, window.innerHeight, lastGridOrder()));
  }
  function switchTo(next: string | null) {
    if (next === null || next === cameraId) return;
    const address = cameraAddress(next);
    if (address !== null) replace(address);
  }

  // Esc goes back, C opens the camera list, 1–0 open the grid's cameras, F full screen: the camera view's keys that
  // mean something here.
  function onKeydown(event: KeyboardEvent) {
    if ((page.mode === 'view' && !eventMissing) || switcherOpen) return;
    const target = event.target instanceof Element ? event.target : null;
    const action = keyAction({
      key: event.key, repeat: event.repeat, signedIn, inDialog: target?.closest('[role="dialog"]') != null,
      allowed: gridKeyAllowed(event, target),
    });
    if (action === 'back') {
      event.preventDefault();
      goBack();
    } else if (action === 'cameras' && switcher) {
      event.preventDefault();
      switcher.openList();
    } else if (action === 'full-screen') {
      event.preventDefault();
      toggleFullScreen();
    } else if (action === 'number') {
      const next = cameraForNumberKey(event.key, $catalog ?? [], savedLayout(), window.innerWidth, window.innerHeight, cameraId, lastGridOrder());
      if (next === null) return;
      event.preventDefault();
      switchTo(next);
    }
  }

  // The bar is over these pages too, in the same windows as over the camera view (CameraScreen.svelte).
  let width = $state(window.innerWidth), height = $state(window.innerHeight);
  const hasBar = $derived(titleBarFor(width, height));
  const settingsHref = $derived(admin && page.mode === 'disabled' ? `/settings/cameras/${cameraId}` : null);

  // The document's title names the camera, as the camera view's does.
  $effect(() => {
    if (page.mode === 'view') return;
    const mine = `${name} · Spywake`;
    document.title = mine;
    return () => { if (document.title === mine) document.title = 'Spywake'; };
  });
</script>

<svelte:document onkeydown={onKeydown} />
<svelte:window bind:innerWidth={width} bind:innerHeight={height} />

{#snippet bar()}
  {#if hasBar}
    <CameraTitleBar shown={true} {settingsHref} {plainMotion}><CameraTools place="bar" shown={true} /></CameraTitleBar>
  {/if}
{/snippet}

{#if eventMissing}
  <div class="camera-page" data-camera-screen data-camera={cameraId} data-state="event-missing" class:barred={hasBar}>
    {@render bar()}
    <header class="overlay">
      <a class="back" href={back.href} aria-label={back.label} title="{back.label} (Esc)" onclick={onBackClick}>
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M12.5 4.5 7 10l5.5 5.5" /></svg>
      </a>
    </header>
    <main class="body">
      <h1 class="headline" data-event-missing>{EVENT_NOT_HERE.headline}</h1>
      <p class="detail">{EVENT_NOT_HERE.detail}</p>
    </main>
  </div>
{:else if page.mode === 'view'}
  {#key made}
    <CameraScreen bind:this={view} id={cameraId} {resume} {plainMotion} />
  {/key}
{:else}
  <div class="camera-page" data-camera-screen data-camera={cameraId} data-state={page.mode} class:barred={hasBar}>
    {@render bar()}
    <header class="overlay">
      <a class="back" href={back.href} aria-label={back.label} title="{back.label} (Esc)" onclick={onBackClick}>
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M12.5 4.5 7 10l5.5 5.5" /></svg>
      </a>
      {#if page.mode === 'disabled'}
        <CameraSwitcher
          bind:this={switcher}
          {cameraId}
          {name}
          shown={true}
          lists={listsNow}
          onswitch={switchTo}
          onopenchange={(open) => { switcherOpen = open; }}
        />
      {:else}
        <span class="name">{name}</span>
      {/if}
    </header>
    <main class="body">
      {#if page.mode === 'disabled'}
        {#if hiddenMotionNoted(foundItem, plainMotion)}
          <p class="hidden-note" data-hidden-motion-note>{HIDDEN_MOTION_NOTE}</p>
        {/if}
        <EventSnapshot item={foundItem} lookup={lookupKind} />
        <h1 class="headline" data-disabled-headline>{text.headline}</h1>
        <p class="detail">{text.detail}</p>
        {#if text.seeEvents || text.settings}
          <p class="actions">
            {#if text.seeEvents}<a class="button primary" href={text.seeEvents} data-see-events>{SEE_EVENTS}</a>{/if}
            {#if text.settings}<a class="button" href={text.settings} data-make-active>{MAKE_ACTIVE}</a>{/if}
          </p>
        {/if}
      {:else if gone}
        <h1 class="headline" data-removed-headline>{gone.headline}</h1>
        <p class="detail">{gone.detail}</p>
      {/if}
    </main>
  </div>
{/if}

<style>
  .camera-page {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: #000;
    color: var(--sw-text);
  }

  .barred {
    --row-h: 44px;
  }

  .barred .overlay {
    padding-top: calc(var(--camera-bar-h, calc(var(--sw-bar) + env(safe-area-inset-top))) + var(--sw-2));
  }

  .overlay {
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    padding: max(10px, env(safe-area-inset-top)) max(var(--sw-5), env(safe-area-inset-right)) var(--sw-2) max(var(--sw-5), env(safe-area-inset-left));
  }

  .back {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--row-h, var(--sw-hit-pointer));
    height: var(--row-h, var(--sw-hit-pointer));
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    color: var(--sw-text);
    touch-action: manipulation;
  }

  /* A control with the keyboard's focus looks like one under the pointer: no ring. */

  :is(.back, .button:not(.primary)):is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .ic {
    width: 20px;
    height: 20px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .name {
    font-weight: var(--sw-weight-semibold);
  }

  .body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sw-2);
    padding: var(--sw-5);
    text-align: center;
  }

  .headline {
    margin: var(--sw-3) 0 0;
    font-size: var(--sw-size-title);
    font-weight: var(--sw-weight-semibold);
  }

  .detail {
    margin: 0;
    color: var(--sw-text-2);
    font-size: var(--sw-size-small);
  }

  /* The Hidden note above a plain motion incident's snapshot, as the camera view shows it. */
  .hidden-note {
    max-width: 100%;
    margin: 0 0 var(--sw-3);
    padding: var(--sw-2) var(--sw-4);
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass);
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
    text-align: center;
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: var(--sw-3);
    margin: var(--sw-4) 0 0;
  }

  .button {
    display: inline-flex;
    align-items: center;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    color: var(--sw-text);
    text-decoration: none;
    touch-action: manipulation;
  }

  .button.primary {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
    font-weight: var(--sw-weight-semibold);
  }

  @media (pointer: coarse) {
    .back,
    .button {
      min-height: var(--sw-hit-touch);
    }

    .back {
      width: var(--sw-hit-touch);
      height: var(--sw-hit-touch);
    }
  }
</style>
