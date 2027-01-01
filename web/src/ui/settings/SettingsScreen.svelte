<!--
  The Settings screen: the sidebar and the page of the section the address
  names; /settings opens the first section on a wide screen and is the list of sections on a phone, where each section
  is its own page with "‹ Settings". Sections a person may not see are left out everywhere (sidebar, search, counts).
  While this person's access is being checked again (a mirror reset that threw its entries away, or a 403), the admin
  pages, their open sheets, search entries and counts go at once and the page says "Checking your access…"; then it
  shows what the new session allows, and an admin's address becomes This device with a line saying why.
  Keys: / or ⌘F focuses search (on a phone section page, it opens the list first); ↑ ↓ move in the sidebar; Esc goes
  back on a phone or from a sub-page. After a navigation, focus goes to the row search opened or the page's heading,
  except while ↑ ↓ move through the sidebar.
  The section lifetime controls actions, unsent work and progress. Settings PUTs and DELETEs already sent finish
  under the authorized sign-in. A later page waits for its item's queue before showing controls.
-->
<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import { derived, get, writable } from 'svelte/store';
  import { currentLayout, watchLayout, type Layout } from '../layout';
  import { currentRoute, navigate, replace, subscribeRoute, type QueryPair, type Route } from '../router';
  import { useSession } from '../session-context';
  import { layerOpen, plainEscape } from '../keys';
  import { openSheets } from '../SettingsDialog.svelte';
  import { itemIn } from '../mirror-items';
  import { AWAY_CAPABILITY, AWAY_OFFERED, awayOffered } from './away';
  import SectionPage from './SectionPage.svelte';
  import { provideSettings } from './context';
  import { DOWN_WATCH_CAPABILITY, DOWN_WATCH_OFFERED, downWatch, downWatchOffered } from './down-watch';
  import { Lifetime, type WriteNotice } from './engine';
  import { settingsWrites } from './write-session';
  import { DEMOTED, VIEWER_ONLY } from './lines';
  import { ATTENTION, PAGES } from './pages';
  import { OWN_NAME_CAPABILITY, OWN_NAME_OFFERED, ownName, ownNameOffered } from './own-name';
  import { PLUS_CAPABILITY, PLUS_OFFERED, plusAccess, plusAddressed } from './plus';
  import { sectionFor, visibleSections, type Attention, type Role, type SectionId } from './sections';
  import SettingsPage from './SettingsPage.svelte';
  import SettingsSidebar from './SettingsSidebar.svelte';

  let { segments, extra }: { segments: readonly string[]; extra?: readonly QueryPair[] } = $props();

  const session = useSession();
  const { recorder, access, connection } = session;
  const writes = settingsWrites(session);
  const { notices } = writes;
  let seen: readonly WriteNotice[] = [];
  $effect(() => {
    if (role === 'admin') seen = $notices;
  });
  onDestroy(() => writes.dismiss(seen));

  let waiting = $state(false);
  let path: string | undefined;
  let waitFor: Promise<unknown> | null = null;
  function followRoute(route: Route, reopened = false) {
    const next = route.screen === 'settings' ? '/settings/' + route.segments.join('/') : '';
    if (path === next && !reopened) return;
    // Back and programmatic navigation don't blur a field before its page is torn down.
    const focused = document.activeElement;
    if (path && path !== next && focused instanceof HTMLInputElement && focused.hasAttribute('data-settings-autosave')) focused.blur();
    path = next;
    const state = writes.current();
    const cameraId = route.screen === 'settings' && route.segments[0] === 'cameras' && route.segments.length === 2 ? route.segments[1] : null;
    const login = cameraId ? itemIn(get(session.entries), 'camera', cameraId)?.value.credential_id : undefined;
    const pending = next ? state.pendingAt(next === '/settings/' ? '/settings/cameras' : next, login ? [`credential/${login}`] : []) : null;
    waitFor = pending;
    waiting = pending !== null;
    if (pending) void pending.then(() => { if (waitFor === pending) waiting = false; });
  }
  followRoute(currentRoute());
  onDestroy(subscribeRoute((route) => followRoute(route)));
  let accessWasCurrent = get(access) === 'current';
  onDestroy(access.subscribe((value) => {
    if (value === 'current' && !accessWasCurrent) followRoute(currentRoute(), true);
    accessWasCurrent = value === 'current';
  }));

  let layout = $state<Layout>(currentLayout());
  $effect(() => watchLayout((next) => { layout = next; }));
  const phone = $derived(layout.compact);
  const phoneStore = writable(currentLayout().compact);
  $effect(() => { phoneStore.set(phone); });

  /** While access is being checked, or the check failed: admin content stays hidden. */
  const checking = $derived($access !== 'current');
  const checkFailed = $derived($access === 'check-failed');
  /**
   * The sign-in has ended (expiry, sign-out, a 401) and the signed-out sheet is up: the recorder store keeps the old
   * identity so the screen behind keeps its layout, but the admin pages and every sheet they opened go at once, as
   * while access is checked, without moving the address or saying anything.
   */
  const signedOut = $derived($session.phase !== 'signed-in');
  /** While access is checked, or after the sign-in ended, only what everyone may see. */
  const role = $derived<Role | null>(checking || signedOut ? null : ($recorder?.session.role ?? null));
  const demo = $derived($recorder?.info.demo === true);
  /** The server's own, and Spywake+ only where its service takes keys, which the server is asked once. */
  const serverCapabilities = $derived([...($recorder?.info.capabilities ?? []), ...($plusAccess?.offered ? [PLUS_OFFERED] : [])]);
  const asksPlus = $derived(role === 'admin' && ($recorder?.info.capabilities.includes(PLUS_CAPABILITY) ?? false));
  $effect(() => (asksPlus ? () => plusAccess.set(null) : undefined));
  /** Asked until there is an answer: again after a while, and as soon as the server is back. */
  const plusMissing = $derived(asksPlus && !$connection.down && $plusAccess === null);
  $effect(() => {
    if (!plusMissing) return;
    const looking = new AbortController();
    const look = async () => {
      const result = await session.client.plus(looking.signal);
      if (result.ok && !looking.signal.aborted) plusAccess.set(result.value);
    };
    void look();
    const timer = setInterval(() => { void look(); }, 10_000);
    return () => {
      clearInterval(timer);
      looking.abort();
    };
  });
  const sections = $derived(visibleSections(role, serverCapabilities, demo));
  /** Search offers a name of one’s own, the email when the server is down and the watching from away switch only where the page shows them, which the server is asked once. */
  const asksNames = $derived(role === 'admin' && serverCapabilities.includes(OWN_NAME_CAPABILITY));
  const namesOffered = $derived(asksNames && ($ownName?.offered ?? $ownNameOffered));
  const asksDown = $derived(role === 'admin' && serverCapabilities.includes(DOWN_WATCH_CAPABILITY));
  const downOffered = $derived(asksDown && ($downWatch?.offered ?? $downWatchOffered));
  const capabilities = $derived([...serverCapabilities, ...($awayOffered ? [AWAY_OFFERED] : []), ...(namesOffered ? [OWN_NAME_OFFERED] : []),
    ...(downOffered ? [DOWN_WATCH_OFFERED] : [])]);
  $effect(() => {
    if (!asksDown) return;
    const looking = new AbortController();
    void session.client.downWatch(looking.signal).then((result) => { if (result.ok) downWatchOffered.set(result.value.offered); });
    return () => looking.abort();
  });
  $effect(() => {
    if (!asksNames) return;
    const looking = new AbortController();
    void session.client.ownName(looking.signal).then((result) => { if (result.ok) ownNameOffered.set(result.value.offered); });
    return () => looking.abort();
  });
  const asksAway = $derived(role === 'admin' && serverCapabilities.includes(AWAY_CAPABILITY));
  $effect(() => {
    if (!asksAway) return;
    const looking = new AbortController();
    void session.client.peerAccess(looking.signal).then((result) => { if (result.ok) awayOffered.set(result.value.offered); });
    return () => looking.abort();
  });
  const at = $derived(sectionFor(segments, role,
    plusAddressed($plusAccess, asksPlus) ? [...serverCapabilities, PLUS_OFFERED] : serverCapabilities, demo));
  /** The section whose page is drawn: the one named, or on a wide screen the first for /settings. */
  const shown = $derived(at.kind === 'section' ? at.section : at.kind === 'root' && !phone ? sections[0] : null);
  const entry = $derived(shown ? PAGES[shown.id] : null);
  const rest = $derived(at.kind === 'section' ? at.rest : []);
  const unknown = $derived(at.kind === 'unknown' || (shown !== null && rest.length > 0 && !entry?.subpages));

  // The lifetime writers and actions belong to: worked out when one is made (before this screen's effects run) and
  // whenever the session, access or the section shown changes, so a demotion, a sign-out or another page ends it at once.
  let life = new Lifetime();
  let lifeKey: string | null = null;
  let closed = false;
  const mayWrite = () => session.signInGeneration() !== null && get(access) === 'current' && get(recorder)?.session.role === 'admin';
  function currentLife(): Lifetime {
    const generation = closed || !mayWrite() ? null : session.signInGeneration();
    const key = generation === null ? null : `${generation}/${untrack(() => shown?.id) ?? ''}`;
    if (key !== lifeKey || (key === null && life.alive)) {
      life.end();
      lifeKey = key;
      life = new Lifetime();
      if (key === null) life.end();
    }
    return life;
  }
  const following = [session.subscribe(() => currentLife()), recorder.subscribe(() => currentLife()), access.subscribe(() => currentLife())];
  $effect(() => {
    void shown?.id;
    untrack(currentLife);
  });
  onDestroy(() => {
    closed = true;
    for (const stop of following) stop();
    life.end();
  });

  provideSettings({
    engine: {
      connected: () => !get(connection).down,
      allowed: mayWrite,
      lifetime: currentLife,
      writeSession: writes.current,
      forbidden: () => { void session.checkAccess(); },
      reconnected: (run) => {
        let was = get(connection).down;
        return connection.subscribe((now) => {
          if (was && !now.down) run();
          was = now.down;
        });
      },
    },
    canWrite: () => !get(connection).down && mayWrite() && currentLife().alive,
    connection,
    retry: () => session.retryConnection(),
    phone: phoneStore,
  });

  // Each visible section's attention, from the session, while the screen is open.
  let attention = $state.raw<ReadonlyMap<SectionId, Attention>>(new Map());
  $effect(() => {
    const publishing = sections.filter((section) => ATTENTION[section.id]);
    if (!publishing.length) {
      attention = new Map();
      return;
    }
    const all = derived(publishing.map((section) => ATTENTION[section.id]!(session)),
      (values) => new Map(publishing.map((section, i) => [section.id, values[i]] as const)));
    return all.subscribe((value) => { attention = value; });
  });

  // A demotion, or a viewer following an admin's link: This device, with a line saying why. A confirmed change
  // from admin is caught wherever the person is in Settings, the list included.
  let wasAdmin = false;
  let note = $state<string | null>(null);
  $effect(() => {
    if (role === null) return;
    if (wasAdmin && role !== 'admin') note = DEMOTED;
    wasAdmin = role === 'admin';
  });
  $effect(() => {
    if (checking || signedOut || at.kind !== 'hidden') return;
    note ??= wasAdmin ? DEMOTED : VIEWER_ONLY;
    replace('/settings/device');
  });
  $effect(() => {
    if (at.kind === 'section' && at.section.id !== 'device') note = null;
  });

  // Search opened the page at a row: scrolled to it with a brief wash, and the address loses `row`.
  let content: HTMLElement | undefined = $state();
  let found: Element | null = null;
  const row = $derived(extra?.find(([key]) => key === 'row')?.[1] ?? null);
  $effect(() => {
    const id = row;
    if (!id || checking || waiting) return;
    const where = segments;
    const others = extra?.filter(([key]) => key !== 'row');
    void tick().then(() => {
      const element = content?.querySelector(`[data-settings-row="${CSS.escape(id)}"]`) ?? null;
      found?.removeAttribute('data-found');
      found = element;
      if (element instanceof HTMLElement) {
        element.setAttribute('data-found', '');
        element.scrollIntoView({ block: 'center' });
        // Focus goes to the row search opened.
        if (element.tabIndex < 0 && !element.hasAttribute('tabindex')) element.setAttribute('tabindex', '-1');
        element.focus({ preventScroll: true });
      } else {
        focusHeading();
      }
      replace({ screen: 'settings', segments: where, extra: others?.length ? others : undefined });
    });
  });

  // After a navigation, focus goes to the destination's heading (the row has its own effect above), unless ↑ ↓ are
  // moving through the sidebar, or a shortcut is taking it to search.
  let screen: HTMLElement | undefined = $state();
  let keepFocus = false;
  let lastPath: string | null = null;
  let lastWaiting = false;
  const waitingBack = $derived.by(() => {
    if (!shown || !rest.length) return undefined;
    if (shown.id === 'cameras' && rest.length > 1) {
      return { href: `/settings/cameras/${rest[0]}`, label: get(session.catalog)?.find((camera) => camera.id === rest[0])?.name ?? 'Camera' };
    }
    if (shown.id === 'recording' && rest.length > 2) return { href: `/settings/recording/presets/${rest[1]}`, label: 'Preset' };
    return { href: `/settings/${shown.id}`, label: shown.label };
  });
  function focusHeading() {
    screen?.querySelector<HTMLElement>('[data-settings-heading], [data-settings-root] h1, [data-access-checking]')?.focus({ preventScroll: true });
  }
  $effect(() => {
    const path = segments.join('/');
    if (path === lastPath && waiting === lastWaiting) return;
    const first = lastPath === null;
    lastPath = path;
    lastWaiting = waiting;
    if (first || (row && !waiting)) return;
    if (keepFocus) {
      keepFocus = false;
      return;
    }
    void tick().then(focusHeading);
  });

  /**
   * ↑ or ↓ in the sidebar is taking the address to `href`: on a wide screen focus stays in the list, which stays. On a
   * phone the list goes, so focus goes to the destination's heading; a step to the address already open changes
   * nothing, and any click clears the exception, so it never reaches the next navigation.
   */
  function step(href: string) {
    keepFocus = !phone && href !== window.location.pathname;
  }

  let sidebar: SettingsSidebar | undefined = $state();
  let searchWanted = $state(false);
  $effect(() => {
    if (!searchWanted || !sidebar) return;
    searchWanted = false;
    sidebar.focusSearch();
  });
  function onkeydown(event: KeyboardEvent) {
    // A key held down, a composition, or a layer over the screen (a sheet, a dialog, a menu): none of these keys.
    if (event.repeat || event.isComposing || layerOpen()) return;
    const target = event.target as HTMLElement | null;
    const typing = !!target?.closest('input, textarea, select, [contenteditable="true"]');
    if (((event.key === '/' && !event.metaKey && !event.ctrlKey && !event.altKey) || ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'f')) && !typing && get(openSheets) === 0) {
      event.preventDefault();
      // On a phone a section page has no sidebar: the shortcut opens the list and focuses its search.
      if (phone && at.kind !== 'root') {
        keepFocus = true;
        searchWanted = true;
        navigate('/settings');
      } else {
        sidebar?.focusSearch();
      }
    } else if (plainEscape(event) && !event.defaultPrevented && !typing && get(openSheets) === 0) {
      if (shown && rest.length && entry?.subpages) navigate(`/settings/${shown.id}`);
      else if (phone && at.kind !== 'root') navigate('/settings');
    }
  }
</script>

<svelte:window {onkeydown} onclickcapture={() => { keepFocus = false; }} />

{#snippet accessLine()}
  {#if checking}
    <p class="checking" role="status" tabindex="-1" data-access-checking>
      Checking your access…
      {#if checkFailed}<button type="button" class="again" data-access-again onclick={() => { void session.checkAccess(); }}>Try Again</button>{/if}
    </p>
  {:else if note}
    <p class="checking" role="status" data-access-line>{note}</p>
  {/if}
  {#if role === 'admin'}
    {#each $notices as notice (notice)}
      <p class="checking unsaved" role="status" data-settings-unsaved>
        {#if notice.unclear}
          Couldn't confirm this change was saved. {notice.setting}{notice.name ? ` for ${notice.name}` : ''}.
        {:else}
          {notice.setting}{notice.name ? ` for ${notice.name}` : ''} wasn't saved.
        {/if}
        <a href={notice.href} onclick={() => writes.dismiss([notice])}>Open {notice.name ?? 'settings'}</a>
      </p>
    {/each}
  {/if}
{/snippet}

<div class="settings" class:phone data-settings-screen bind:this={screen}>
  {#if !phone || at.kind === 'root'}
    <SettingsSidebar bind:this={sidebar} {sections} {capabilities} current={shown?.id ?? null} {attention} root={phone}
      status={phone ? accessLine : null} onstep={step} />
  {/if}
  {#if !(phone && at.kind === 'root')}
    <div class="content" bind:this={content}>
      {#if checking || role === 'admin' && $notices.length}
        {@render accessLine()}
      {/if}
      {#if checking || signedOut}
        <!-- The signed-out sheet is over this: the page waits for the next sign-in. -->
      {:else if waiting && shown}
        <SectionPage section={shown} back={waitingBack} description={null}
          title={shown.id === 'cameras' && rest[0] ? (get(session.catalog)?.find((camera) => camera.id === rest[0])?.name ?? 'Camera') : shown.label}>
          <p class="checking" role="status">Waiting for the previous change…</p>
        </SectionPage>
      {:else if unknown || !shown || !entry}
        {#if at.kind !== 'hidden'}
          <SettingsPage section="unknown" title="Nothing in Settings at this address" back={phone ? { href: '/settings', label: 'Settings' } : null} offline={null} onretry={() => {}}>
            <p class="lost"><a href="/settings">Go to Settings</a></p>
          </SettingsPage>
        {/if}
      {:else}
        {@const Page = entry.page}
        <Page section={shown} {rest} note={shown.id === 'device' ? note : null} />
      {/if}
    </div>
  {/if}
</div>

<style>
  .settings {
    flex: 1;
    min-height: 0;
    width: 100%;
    display: flex;
    text-align: left;
  }

  .content {
    flex: 1;
    min-width: 0;
    overflow: auto;
  }

  .phone .content,
  .phone :global([data-settings-root]) {
    overflow: auto;
  }

  .checking {
    margin: 26px auto;
    max-width: 780px;
    padding: 0 var(--sw-8);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  :global([data-settings-root]) .checking {
    margin: 0 var(--sw-2) var(--sw-5);
    padding: 0;
  }

  .unsaved {
    width: calc(100% - 2 * var(--sw-8));
    max-width: calc(780px - 2 * var(--sw-8));
    box-sizing: border-box;
    overflow-wrap: anywhere;
    padding: 10px 14px;
    border-radius: 10px;
    background: rgba(217, 164, 65, 0.1);
    box-shadow: inset 0 0 0 1px rgba(217, 164, 65, 0.35);
    color: var(--sw-text);
  }

  :global([data-settings-root]) .unsaved {
    width: auto;
    padding: 10px 14px;
  }

  .unsaved a {
    color: var(--sw-accent);
    overflow-wrap: anywhere;
  }

  .again {
    margin-left: var(--sw-2);
    min-height: 28px;
    padding: 0 11px;
    border: 0;
    border-radius: 7px;
    background: var(--sw-control);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
    color: var(--sw-text);
    font: inherit;
    cursor: pointer;
  }

  .lost {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
  }

  .lost a {
    color: var(--sw-accent);
  }
</style>
