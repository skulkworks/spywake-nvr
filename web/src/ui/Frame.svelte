<script lang="ts">
  import { tick, type Snippet } from 'svelte';
  import ActionMenu, { type MenuItem } from './ActionMenu.svelte';
  import type { BAR_STEPS } from './bar-fit';
  import BoxesMenu from './BoxesMenu.svelte';
  import CameraPage from './CameraPage.svelte';
  import { todayCountFor } from './events-tab';
  import GridScreen from './GridScreen.svelte';
  import { currentLayout, watchLayout, type Layout } from './layout';
  import { addressWithOverview, gridTimeInRoute, gridPlaybackTime, overviewAvailable, overviewInRoute } from './grid-overview';
  import { arrangeMode, pressArrange } from './arrange-mode';
  import { HOLD_CAP_US } from '../lib/sw/live-hold';
  import { deviceSettings } from './device-settings';
  import { fullScreenButton, ICONS } from './grid-icons';
  import { readoutSwitch } from './grid-readout';
  import { gridOpening, gridTools, gridTotals, gridVisibility, overviewLabel, VISIBILITY, visibilityMenu } from './grid-tools';
  import { fetchAhead, fetchScreen, isLate, lateScreens, recover, type Missing } from './late-screens';
  import { measuredHold } from './measured-hold';
  import { currentRoute, handleLinkClick, navigate, replace, subscribeRoute, type Route } from './router';
  import { useSession } from './session-context';
  import SignIn from './SignIn.svelte';
  import type { TicketProblem } from './account-sign-in';
  import { DEMO } from './demo';
  import KeysSheet from './KeysSheet.svelte';
  import { fullScreenAvailable, layerOpen, toggleFullScreen } from './keys';
  import LinkBanner from './LinkBanner.svelte';
  import { formatDayLabel, formatTime } from './timeline/timezone';
  import { NOT_REACHED, tooManyWindowsWords, watchLink } from './link-status';
  import WindowBar from './WindowBar.svelte';
  import HomeAway from './HomeAway.svelte';
  import { modeUsed } from './house-mode';
  import { mediaWaitingForSlot, watchSlotWait } from '../lib/sw/media-proxy';

  // Screens draw from `recorder`: the recorder's information and the session, there while signed in and while the
  // sheet is up, null otherwise. Without it, or on the sign-in address, the frame draws only the sign-in screen,
  // with the brand and no navigation.
  let { linkToken = null, ticketProblem = null, onticketseen }: {
    linkToken?: string | null;
    ticketProblem?: TicketProblem | null;
    /** The person has read that this browser is signed in as someone else, and stays so. */
    onticketseen?: () => void;
  } = $props();

  const session = useSession();
  const recorder = session.recorder;
  const sessionEvents = session.events;
  // How plain motion is shown: from the server's Viewing with viewing.v1, faint otherwise.
  const viewingRules = session.viewingRules;
  const plainMotion = $derived($viewingRules.plainMotion);

  let route = $state<Route>(currentRoute());
  let layout = $state<Layout>(currentLayout());

  $effect(() => subscribeRoute((next) => { route = next; }));
  $effect(() => watchLayout((next) => { layout = next; }));
  $effect(() => {
    document.addEventListener('click', handleLinkClick);
    return () => document.removeEventListener('click', handleLinkClick);
  });

  const showChrome = $derived(route.screen !== 'camera');
  const signInOnly = $derived($recorder === null || route.screen === 'sign-in');

  // A visit to a demo server: every screen but a camera's says so at its foot, with the way out.
  const demoStrip = $derived(!signInOnly && showChrome && $recorder?.info.demo === true);
  let leaving = $state(false);
  let leaveFailed = $state(false);
  async function leaveDemo() {
    leaving = true;
    leaveFailed = !(await session.signOut());
    leaving = false;
  }

  // The link to the server: the pill in the top bar, and the line or the banner under it.
  const connection = session.connection;
  const link = watchLink(connection);
  // Too many windows: this window's media waits for a slot, and says so until it has one.
  let waitingForSlot = $state(mediaWaitingForSlot());
  $effect(() => watchSlotWait(() => { waitingForSlot = mediaWaitingForSlot(); }));
  const windowsWords = $derived(waitingForSlot ? tooManyWindowsWords($recorder?.info.limits.media_instances_per_credential) : null);
  const linkPill = $derived(signInOnly ? null : $link.kind === 'reconnecting' ? 'Reconnecting…' : $link.kind === 'offline' ? 'Offline' : null);

  // Settings and Events come in files of their own (late-screens.ts), asked for again when the server is back.
  $effect(() => { if (!signInOnly) return fetchAhead(); });
  const late = $derived(!signInOnly && isLate(route.screen) ? route.screen : null);
  const linkDown = $derived($connection.down);
  let missing = $state<Missing | null>(null);
  let asked = $state(0);
  $effect(() => {
    void linkDown;
    void asked;
    if (!late || $lateScreens[late]) {
      missing = null;
      return;
    }
    let wanted = true;
    // With Settings there, a change made in it may still be on its way to the server: the person reloads, not the page.
    const mayReload = () => wanted && !$lateScreens.settings;
    fetchScreen(late).catch(async () => {
      const why = await recover(mayReload);
      if (wanted) missing = why;
    });
    return () => { wanted = false; };
  });

  // The Events tab: there while this server has analysis, with today's count from the server.
  const cameraEvents = $derived($recorder?.info.capabilities.includes('incidents.camera_events') ?? false);
  let todayCount = $state<number | null>(null);
  $effect(() => {
    const events = $sessionEvents;
    const value = $recorder;
    const motion = plainMotion;
    const includeCamera = cameraEvents;
    if (!events || !value) return;
    return todayCountFor(events, value.info.timezone, () => session.serverNowUs(), (count) => { todayCount = count; }, motion, undefined, includeCamera);
  });
  const eventsTab = $derived($sessionEvents !== null);

  // ⌘, (Ctrl+, elsewhere) opens Settings from any screen while signed in, also while typing,
  // but never past an open layer (a sheet, a dialog or a menu), nor for a key held down.
  function onkeydown(event: KeyboardEvent) {
    if (signInOnly || event.key !== ',' || !(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey) return;
    if (event.repeat || event.isComposing || event.defaultPrevented || layerOpen()) return;
    event.preventDefault();
    if (currentRoute().screen !== 'settings') navigate('/settings');
  }

  // The grid's control in the top bar: the all-cameras timeline's button, shown on
  // the grid while it can show the sheet (signed in, with tiles), pressed while the address has it open. It writes
  // the address as T does, replacing the entry.
  const overviewButton = $derived(!signInOnly && route.screen === 'grid' && $overviewAvailable);
  const gridTimeUs = $derived(gridTimeInRoute(route) === null ? null : $gridPlaybackTime ?? gridTimeInRoute(route));
  const gridZone = $derived($recorder?.info.timezone ?? 'UTC');
  const overviewPressed = $derived(overviewInRoute(route));
  // Where the person is, for the cheat sheet: its sections for this screen come first.
  const keyPlace = $derived(
    signInOnly ? { screen: 'other' as const }
      : route.screen === 'grid' ? { screen: 'grid' as const, overview: overviewPressed, arranging: $arrangeMode.active }
      : route.screen === 'camera' ? { screen: 'camera' as const }
      : route.screen === 'events' ? { screen: 'events' as const }
      : route.screen === 'settings' ? { screen: 'settings' as const }
      : { screen: 'other' as const },
  );
  function toggleOverview() {
    const address = addressWithOverview(currentRoute(), !overviewInRoute(currentRoute()));
    if (address !== null) replace(address);
  }
  // Arrange: beside the timeline's button, while the grid has tiles to arrange. While arranging it is pressed,
  // reads "Done" and is Done.
  const arrangeButton = $derived(!signInOnly && route.screen === 'grid' && $arrangeMode.available);

  // The Mac app's other tools (WEBTOP): Boxes, Performance figures and Full screen, there with tiles and not while they
  // are arranged. Where they don't fit (`bar-fit.ts`) they are one menu, Grid options.
  const tools = $derived(!signInOnly && route.screen === 'grid' ? $gridTools : null);
  // Without detection there are no boxes to turn off: B does nothing, and the menu has the pictures' Fill or Whole alone.
  const boxesOn = $derived(!eventsTab || $deviceSettings.boxes);
  const boxesLabel = $derived(boxesOn ? 'Boxes' : 'Boxes off');
  const boxesIcon = $derived(boxesOn ? ICONS.boxes : ICONS.boxesOff);
  let boxesMenu = $state<BoxesMenu | null>(null);
  // The menu's own word on it, never a copy: with the menu gone it is closed.
  const boxesOpen = $derived(boxesMenu?.isOpen() ?? false);
  const mayFullScreen = fullScreenAvailable();
  let fullScreen = $state(document.fullscreenElement !== null);
  const fullButton = $derived(fullScreenButton(fullScreen));
  type MenuUnder = { readonly opener: HTMLElement; readonly at: { x: number; y: number; end: true } };
  /** Where a menu opens: under its button, their right edges in line. */
  function under(button: HTMLElement): MenuUnder {
    const box = button.getBoundingClientRect();
    return { opener: button, at: { x: box.right, y: box.bottom + 6, end: true } };
  }
  let options = $state.raw<MenuUnder | null>(null);
  // Camera visibility, for admins, as the Mac app has it: the cameras to hide, and the hidden ones to show again, each in a
  // menu of its own. Also with no camera on the grid, where it is the way back.
  const visibility = $derived(!signInOnly && route.screen === 'grid' ? $gridVisibility : null);
  let visibilityAt = $state.raw<MenuUnder | null>(null);
  let visibilityPart = $state<'hide' | 'show' | null>(null);
  function openVisibility(opener: HTMLElement, part: typeof visibilityPart = null) {
    visibilityAt = under(opener);
    visibilityPart = part;
  }
  $effect(() => { if (!tools && !visibility) options = null; });
  $effect(() => { if (!visibility) visibilityAt = null; });
  const visibilityItems = $derived.by((): MenuItem[] => {
    const each = visibility;
    if (!each) return [];
    const opener = visibilityAt?.opener;
    return visibilityMenu(each, visibilityPart, (part) => { if (opener) openVisibility(opener, part); });
  });

  // Home and Away, after the settings: there once a rule uses it, on the first screen of everybody signed in.
  const mode = session.mode;
  const modeButton = $derived(!signInOnly && route.screen === 'grid' && $mode !== null && modeUsed($mode.rules));
  let homeAway = $state<HomeAway | null>(null);

  // What the bar has given up to fit (`BAR_STEPS`). Each time it is looked at, an open menu stays under its button, or
  // closes when that button is no longer shown.
  let fit = $state('');
  const gaveUp = (step: (typeof BAR_STEPS)[number]) => fit.split(' ').includes(step);
  let topbar = $state<HTMLElement>();
  const isShown = (element: Element) => element.getClientRects().length > 0;
  function fitted(steps: string) {
    fit = steps;
    const follow = (menu: MenuUnder | null) => (menu && isShown(menu.opener) ? under(menu.opener) : null);
    options = follow(options);
    visibilityAt = follow(visibilityAt);
    boxesMenu?.place();
    homeAway?.place();
    const active = document.activeElement;
    if (active && topbar?.contains(active) && !isShown(active)) void keepFocus();
  }
  /** The focus left on nothing, because its control went, goes to the first of the bar's tools shown, or to Settings. */
  async function keepFocus() {
    await tick();
    await new Promise(requestAnimationFrame);
    const active = document.activeElement;
    if (active && active !== document.body && isShown(active)) return;
    [...(topbar?.querySelectorAll<HTMLElement>('.bar-tools button') ?? []), ...(topbar?.querySelectorAll<HTMLElement>('.settings-link') ?? [])].find(isShown)?.focus({ preventScroll: true });
  }
  // A menu that closes gives the focus back to its button; what was chosen, or what closed the menu, may take that away.
  const menuOpen = $derived(options !== null || visibilityAt !== null || boxesOpen);
  $effect(() => {
    if (!menuOpen) return;
    return () => { if (route.screen === 'grid') void keepFocus(); };
  });
  const optionItems = $derived.by((): MenuItem[] => {
    const opener = options?.opener ?? null;
    return [
      ...(tools ? [
        { id: 'boxes', label: boxesLabel, icon: boxesIcon, run: () => boxesMenu?.openMenu(opener) },
        { id: 'performance', label: 'Performance figures', icon: ICONS.performance, checked: $readoutSwitch, run: () => readoutSwitch.set(!readoutSwitch.on) },
        ...(mayFullScreen ? [{ id: 'full-screen', label: fullButton.label, icon: fullButton.icon, run: () => toggleFullScreen() }] : []),
      ] : []),
      ...(overviewButton && gaveUp('timeline') ? [{ id: 'timeline', label: overviewLabel(overviewPressed), icon: ICONS.timeline, run: toggleOverview }] : []),
      ...(arrangeButton && gaveUp('arrange') ? [{ id: 'arrange', label: 'Arrange', icon: ICONS.arrange, run: pressArrange }] : []),
      ...(visibility ? [{ id: 'visibility', label: 'Camera visibility', icon: ICONS.visible, group: tools !== null, opens: true, run: () => { if (opener) openVisibility(opener); } }] : []),
    ];
  });
</script>

<svelte:window {onkeydown} />
<svelte:document onfullscreenchange={() => { fullScreen = document.fullscreenElement !== null; }} />

{#snippet icon(path: string)}
  <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={path} /></svg>
{/snippet}

<!-- What the grid shows, after the settings; and the bar's word on the link, in the place of Live, on every screen. -->
{#snippet barState()}
  {#if route.screen === 'grid' && !signInOnly}
    <div class="grid-state" data-grid-state={gridTimeUs === null ? 'live' : 'recorded'}>
      {#if gridTimeUs === null}
        <!-- Said only while the server is there: the pill has the bar's word on the link otherwise. -->
        {#if $link.kind === 'connected'}<span class="grid-live" class:opening={$gridOpening}><span aria-hidden="true"></span>{$gridOpening ? 'Connecting…' : 'Live'}</span>{/if}
        {#if tools && $gridTotals && !$gridOpening && $link.kind === 'connected'}
          <span
            class="grid-totals"
            title={$gridTotals.text}
            data-readout-totals
            data-ticks
            data-readout-playing={$gridTotals.playing}
            data-readout-fps={$gridTotals.fps}
            data-readout-mbps={$gridTotals.mbps}
            data-readout-page={$gridTotals.page}
          ><span class="playing">{`${$gridTotals.playing} playing · `}</span>{$gridTotals.rates}</span>
        {/if}
      {:else}
        <time data-ticks datetime={new Date(gridTimeUs / 1000).toISOString()}><span class="grid-day">{`${formatDayLabel(gridTimeUs, session.serverNowUs(), gridZone)} `}</span><span>{formatTime(gridTimeUs, gridZone, true)}</span></time>
      {/if}
    </div>
  {/if}
  {#if linkPill}
    <span class="link-pill" class:bad={$link.kind === 'offline'} role="status" title={linkPill} data-link-pill={$link.kind}>{linkPill}</span>
  {/if}
{/snippet}

<!-- The settings and the grid's tools, in the Mac app's order, groups and names. -->
{#snippet barTools(gear: Snippet)}
  {#if tools || visibility}
    <div class="bar-group phone-only" class:always={tools !== null}>
      <button
        type="button"
        class="bar-tool"
        aria-label="Grid options"
        aria-haspopup="menu"
        aria-expanded={options !== null}
        title="Grid options"
        data-grid-options
        onclick={(event) => { options = under(event.currentTarget); }}
      >{@render icon(ICONS.options)}</button>
    </div>
  {/if}
  <div class="bar-group main">
    {@render gear()}
    {#if modeButton}<HomeAway bind:this={homeAway} place="bar" />{/if}
    {#if tools}
      <button
        type="button"
        class={['bar-tool', 'bar-opener', 'wide-only', { off: !boxesOn }]}
        aria-label={boxesLabel}
        aria-keyshortcuts={eventsTab ? 'B W' : 'W'}
        aria-haspopup="dialog"
        aria-expanded={boxesOpen}
        title={eventsTab ? 'Boxes (B turns them on or off) and how the pictures fit (W)' : 'How the pictures fit (W)'}
        data-grid-boxes
        onclick={(event) => boxesMenu?.openMenu(event.currentTarget)}
      >{@render icon(boxesIcon)}<svg class="opens" viewBox="0 0 12 12" aria-hidden="true"><path d="M3 4.5 6 7.5 9 4.5" /></svg></button>
      <button
        type="button"
        class="bar-tool wide-only"
        aria-pressed={$readoutSwitch}
        aria-label="Performance figures"
        aria-keyshortcuts="I"
        title="Performance figures (I)"
        data-performance-toggle
        onclick={() => readoutSwitch.set(!readoutSwitch.on)}
      >{@render icon(ICONS.performance)}</button>
      {#if mayFullScreen}
        <button
          type="button"
          class="bar-tool wide-only"
          aria-label={fullButton.label}
          aria-keyshortcuts="F"
          title="{fullButton.label} (F)"
          data-full-screen-toggle
          onclick={() => toggleFullScreen()}
        >{@render icon(fullButton.icon)}</button>
      {/if}
    {/if}
    {#if overviewButton}
      <button
        type="button"
        class={['bar-tool', 'overview-toggle', { on: overviewPressed }]}
        aria-label={overviewLabel(overviewPressed)}
        aria-keyshortcuts="T"
        title="{overviewLabel(overviewPressed)} (T)"
        data-overview-toggle
        onclick={toggleOverview}
      >{@render icon(ICONS.timeline)}</button>
    {/if}
    {#if arrangeButton}
      <!-- Lit while arranging, when it is Done, as the button of that name in the bar under this one. -->
      <button
        type="button"
        class="bar-tool arrange-toggle"
        aria-pressed={$arrangeMode.active}
        aria-label={$arrangeMode.active ? 'Done arranging' : 'Arrange'}
        aria-keyshortcuts={$arrangeMode.active ? undefined : 'A'}
        title={$arrangeMode.active ? 'Done arranging: keep this layout on this device' : 'Arrange this device’s grid (A)'}
        data-arrange-toggle
        onclick={pressArrange}
      >{@render icon(ICONS.arrange)}</button>
    {/if}
  </div>
  {#if visibility}
    <div class="bar-group wide-only">
      <button
        type="button"
        class="bar-tool bar-opener"
        aria-label="Camera visibility"
        aria-haspopup="menu"
        aria-expanded={visibilityAt !== null}
        title="Camera visibility: hide a camera from the grid, or show it again"
        data-grid-visibility
        onclick={(event) => openVisibility(event.currentTarget)}
      >{@render icon(ICONS.visible)}<svg class="opens" viewBox="0 0 12 12" aria-hidden="true"><path d="M3 4.5 6 7.5 9 4.5" /></svg></button>
    </div>
  {/if}
{/snippet}

<div class="sw-frame" class:demo={demoStrip} data-layout={layout.names.join(' ')}>
  {#if showChrome}
    <WindowBar
      bind:bar={topbar}
      signedOut={signInOnly}
      current={route.screen === 'grid' ? 'cameras' : route.screen === 'events' ? 'events' : null}
      events={eventsTab}
      count={todayCount}
      settings={{ href: '/settings', label: 'Settings', current: route.screen === 'settings' }}
      onfit={fitted}
      start={barState}
      children={barTools}
    />
    <!-- Not in the bar: opening one changes nothing that has to fit in it. -->
    {#if !signInOnly}
      {#if tools}
        <BoxesMenu
          bind:this={boxesMenu}
          neededUs={$measuredHold ?? 0}
          capUs={HOLD_CAP_US}
          gridPictures={{ value: tools.pictures, set: tools.setPictures }}
        />
      {/if}
      {#if visibilityAt && visibility}
        {#key visibilityPart}
          <ActionMenu label={VISIBILITY[visibilityPart ?? 'button']} items={visibilityItems} at={visibilityAt.at} opener={visibilityAt.opener} onclose={() => { visibilityAt = null; }} data-visibility-menu={visibilityPart ?? ''} />
        {/key}
      {/if}
      {#if options && (tools || visibility)}
        <ActionMenu label="Grid options" items={optionItems} at={options.at} opener={options.opener} onclose={() => { options = null; }} data-grid-options-menu="" />
      {/if}
    {/if}
  {/if}

  {#if !signInOnly}
    <div class="link-anchor" class:top={!showChrome}>
      <LinkBanner
        kind={$link.kind}
        retryAt={$connection.retryAt}
        place={showChrome ? 'bar' : 'top'}
        banner={route.screen !== 'settings'}
        onretry={() => session.retryConnection()}
        waiting={windowsWords}
      />
    </div>
  {/if}

  {#if signInOnly}
    <main class="screen sign-in" data-screen="sign-in">
      <SignIn passwordMode={route.screen === 'sign-in' ? route.password : undefined} {linkToken} {ticketProblem} {onticketseen} />
    </main>
  {:else if route.screen === 'grid'}
    <main class="screen grid" data-screen="grid">
      <GridScreen />
    </main>
  {:else if route.screen === 'camera'}
    <main class="screen camera" data-screen="camera">
      {#key route.id}
        <CameraPage id={route.id} {plainMotion} />
      {/key}
    </main>
  {:else if route.screen === 'events' && $lateScreens.events}
    {@const EventsScreen = $lateScreens.events}
    <main class="screen events" data-screen="events">
      <EventsScreen {plainMotion} />
    </main>
  {:else if route.screen === 'settings' && $lateScreens.settings}
    {@const SettingsScreen = $lateScreens.settings}
    <main class="screen settings" data-screen="settings">
      <SettingsScreen segments={route.segments} extra={route.extra} />
    </main>
  {:else if late}
    <main class="screen" data-screen={late} aria-busy={!missing}>
      {#if missing === 'offline'}
        <div role="alert"><h1>{NOT_REACHED}</h1></div>
        <button type="button" class="home-link" onclick={() => { asked++; }}>Retry now</button>
      {:else if missing}
        <div role="alert"><h1>This page didn’t load.</h1></div>
        <button type="button" class="home-link" onclick={() => location.reload()}>Reload</button>
      {/if}
    </main>
  {:else}
    <main class="screen" data-screen="not-found">
      <h1>Nothing at this address</h1>
      <a class="home-link" href="/">Back to grid</a>
    </main>
  {/if}

  {#if demoStrip}
    <aside class="demo-strip" data-demo-strip>
      <p role="status">{leaveFailed ? DEMO.away : DEMO.strip}</p>
      <button type="button" class="home-link" disabled={leaving} data-leave-demo onclick={leaveDemo}>{DEMO.leave}</button>
    </aside>
  {/if}

  <KeysSheet place={keyPlace} events={eventsTab} />

  {#if showChrome && !signInOnly}
    <nav class="tabbar" aria-label="Primary">
      <a href="/" aria-current={route.screen === 'grid' ? 'page' : undefined}>
        {@render icon(ICONS.cameras)}
        <span>Cameras</span>
      </a>
      {#if eventsTab}
        <a href="/events" aria-current={route.screen === 'events' ? 'page' : undefined} data-events-tab>
          {@render icon(ICONS.events)}
          <span>Events{#if todayCount !== null}<span class="count" data-events-today>{todayCount}</span>{/if}</span>
        </a>
      {/if}
      <a href="/settings" aria-current={route.screen === 'settings' ? 'page' : undefined}>
        {@render icon(ICONS.settings)}
        <span>Settings</span>
      </a>
    </nav>
  {/if}
</div>

<style>
  .sw-frame {
    display: flex;
    flex-direction: column;
    height: 100dvh;
    overflow: hidden;
    background: var(--sw-base);
    color: var(--sw-text);
  }

  .ic {
    width: 20px;
    height: 20px;
    flex: none;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* The chevron of a button that opens a menu. */
  .opens {
    flex: none;
    width: 10px;
    height: 10px;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* Where the link's line and banner hang: a zero-height layer just under the top bar, over the screen. */
  .link-anchor {
    position: relative;
    height: 0;
    z-index: 25;
  }

  .link-pill {
    flex: none;
    display: inline-flex;
    align-items: center;
    height: 22px;
    padding: 0 var(--sw-4);
    border-radius: var(--sw-r-pill);
    background: color-mix(in srgb, var(--sw-slow) 16%, transparent);
    color: var(--sw-slow);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-semibold);
    white-space: nowrap;
  }

  .link-pill.bad {
    background: color-mix(in srgb, var(--sw-bad) 16%, transparent);
    color: var(--sw-bad);
  }

  .grid-state {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--sw-2);
    margin-left: var(--sw-4);
    font-weight: var(--sw-weight-semibold);
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  .grid-state time {
    display: flex;
    min-width: 0;
  }

  .grid-state time span {
    flex: none;
    white-space: pre;
  }

  /* Short of room, the date gives way: the time of day, with its AM or PM, stays whole. */
  :global([data-fit~='day']) .grid-day {
    display: none;
  }

  .grid-live {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-2);
  }

  .grid-live span {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--sw-live);
  }

  .grid-live.opening span {
    background: var(--sw-text-2);
  }

  .grid-totals {
    padding-left: var(--sw-3);
    font-weight: var(--sw-weight-regular);
    color: var(--sw-text-2);
  }

  /* It is the last thing on the screen, above the phone's tab bar, so it keeps clear of the safe areas and the screen
     above it no longer has to. */
  .demo-strip {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--sw-3) var(--sw-5);
    padding: var(--sw-3) max(var(--sw-5), env(safe-area-inset-right)) max(var(--sw-3), env(safe-area-inset-bottom)) max(var(--sw-5), env(safe-area-inset-left));
    border-top: 1px solid var(--sw-hairline);
    background: var(--sw-chrome);
    color: var(--sw-text-2);
    font-size: var(--sw-size-small);
    line-height: 1.35;
  }

  .demo-strip p {
    margin: 0;
    min-width: 0;
  }

  .demo-strip .home-link {
    flex: none;
  }

  .demo .screen:is(.grid, .events, .settings) {
    padding-bottom: 0;
  }

  /* Bottom tab bar: under 600 px in portrait only (matches BREAKPOINTS.tabBarBelowWidth in layout.ts) */
  .tabbar {
    display: none;
  }

  .screen {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sw-4);
    padding: var(--sw-6);
    text-align: center;
  }

  /* The camera screen fills the window edge to edge; it pads and clears the safe areas itself. */
  .screen.camera {
    align-items: stretch;
    justify-content: flex-start;
    gap: 0;
    padding: 0;
    overflow: hidden;
    background: var(--sw-video);
  }

  /* The grid fills the screen; its own area pads, scrolls and measures itself. It ends above the home indicator
     (a phone held sideways, a tablet); in phone portrait the tab bar's rule below adds the bar to that. */
  .screen.grid {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    justify-content: flex-start;
    gap: 0;
    padding: 0 env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
    overflow: hidden;
    text-align: left;
  }

  /* The events browser fills the screen and lays itself out (EventsScreen.svelte). */
  .screen.events {
    align-items: stretch;
    justify-content: flex-start;
    gap: 0;
    padding: 0 env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
    overflow: hidden;
    text-align: left;
  }

  .count {
    min-width: 18px;
    height: 16px;
    padding: 0 5px;
    margin-left: 2px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-control);
    color: var(--sw-text-2);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-semibold);
    font-variant-numeric: tabular-nums;
    line-height: 16px;
    text-align: center;
  }

  /* Settings lays itself out: a sidebar and a page that scrolls (settings/SettingsScreen.svelte). */
  .screen.settings {
    flex-direction: row;
    align-items: stretch;
    justify-content: flex-start;
    gap: 0;
    padding: 0 env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
    overflow: hidden;
    text-align: left;
  }

  /* The sign-in panel centres itself with auto margins, so a short window scrolls instead of cutting off its top. */
  .screen.sign-in {
    justify-content: flex-start;
  }

  .screen h1 {
    margin: 0;
    font-size: var(--sw-size-title);
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text);
  }


  .home-link {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: var(--sw-hit-pointer);
    min-width: var(--sw-hit-pointer);
    padding: 0 var(--sw-6);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    text-decoration: none;
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out);
  }

  .home-link:is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  :global(.window-bar .bar-group).phone-only {
    display: none;
  }

  /* What the bar gives up when it is short of room, in the order of `BAR_STEPS` (bar-fit.ts), which measures it; the
     brand's and the tabs' part of it is WindowBar's. What it gives up of the tools is in Grid options. */
  :global([data-fit~='playing']) .playing,
  :global([data-fit~='totals']) .grid-totals,
  :global(.window-bar[data-fit~='menu'] .bar-group).wide-only,
  :global([data-fit~='menu'] .bar-group) .wide-only,
  :global([data-fit~='arrange'] .bar-tools:has([data-grid-options])) .arrange-toggle,
  :global(.window-bar[data-fit~='timeline'] .bar-tools:has([data-grid-options])) .overview-toggle {
    display: none;
  }

  :global(.window-bar[data-fit~='menu'] .bar-group).phone-only {
    display: inline-flex;
  }

  :global([data-fit~='pill']) .link-pill {
    width: 10px;
    height: 10px;
    padding: 0;
    overflow: hidden;
    background: currentColor;
    font-size: 0;
  }

  /* Breakpoint: tab bar (width < 600 px and portrait; matches layout.ts) */
  @media (width < 600px) and (orientation: portrait) {
    /* The tabs and the settings move to the bottom bar (WindowBar leaves them out); the grid's timeline and Arrange stay
       in the top bar, the other tools go in Grid options, and the word on the link stands last. */
    :global(.window-bar .bar-tools:has(.always)) .wide-only {
      display: none;
    }

    :global(.window-bar .bar-group).always {
      display: contents;
    }

    .link-pill {
      order: 1;
    }

    .grid-state {
      margin-left: 0;
      font-weight: var(--sw-weight-regular);
    }

    :global([data-fit~='day']) .grid-state {
      flex: 0 1 auto;
      min-width: 0;
    }

    :global([data-fit~='day']) .grid-day {
      display: inline;
      flex: 0 1 auto;
      min-width: 0;
      overflow: hidden;
      text-overflow: ellipsis;
    }

    .tabbar {
      display: flex;
      position: fixed;
      left: 0;
      right: 0;
      bottom: 0;
      z-index: 30;
      height: calc(var(--sw-tabbar) + env(safe-area-inset-bottom));
      padding: 0 env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
      background: rgba(22, 24, 28, 0.94);
      backdrop-filter: blur(16px);
      -webkit-backdrop-filter: blur(16px);
      border-top: 1px solid var(--sw-hairline);
    }

    .tabbar a {
      flex: 1;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      gap: var(--sw-1);
      min-height: var(--sw-hit-touch);
      color: var(--sw-text-3);
      text-decoration: none;
      font-size: var(--sw-size-micro);
      font-weight: var(--sw-weight-medium);
      touch-action: manipulation;
    }

    .tabbar a:is(:hover, :focus-visible) {
      color: var(--sw-text);
      background: var(--sw-lift);
    }

    .tabbar a[aria-current="page"] {
      color: var(--sw-accent-text);
    }

    .tabbar a[aria-current="page"]:is(:hover, :focus-visible) {
      background: var(--sw-lift);
    }

    /* Room for the tab bar, which the sign-in screen does not have. */
    .screen:not(.camera):not(.sign-in):not(.grid):not(.events):not(.settings) {
      padding-bottom: calc(var(--sw-tabbar) + env(safe-area-inset-bottom) + var(--sw-6));
    }

    .screen.grid,
    .screen.events,
    .screen.settings {
      padding-bottom: calc(var(--sw-tabbar) + env(safe-area-inset-bottom));
    }

    .demo-strip {
      justify-content: space-between;
      padding-bottom: var(--sw-3);
      margin-bottom: calc(var(--sw-tabbar) + env(safe-area-inset-bottom));
    }
  }

  @media (pointer: coarse) {
    .home-link {
      min-height: var(--sw-hit-touch);
      min-width: var(--sw-hit-touch);
    }
  }
</style>
