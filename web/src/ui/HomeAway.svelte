<!--
  Home and Away: a button with the mode's icon and word, and what it opens: the two choices with what each does to the
  alert rules, when a chosen Away begins with Start Now, and who switched last. In the top bar of the first screen, where
  the word goes when there is no room for it (`bar-fit.ts`), and in Settings → Notifications. Under its button on a wide
  window; from the bottom on a phone held upright. With the server out of reach it shows the last mode, greyed, and can't
  be pressed. The apps' `HouseModeButton` is the same.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import { ICONS } from './grid-icons';
  import {
    modeIcon, modeLabel, MODES, NOT_ALLOWED, NOT_CONNECTED, NOT_SWITCHED, rulesWords, startsAt, startsWords, switchedWords,
  } from './house-mode';
  import type { HouseMode } from '../lib/sw/api';
  import { plainEscape } from './keys';
  import { bodyLayer, holdTab } from './modal-focus';
  import { owner } from './owner';
  import { useSession } from './session-context';

  let { place: where }: {
    /** A tool in the top bar, or the control of a Settings row. */
    place: 'bar' | 'row';
  } = $props();

  const session = useSession();
  const { mode, connection, recorder } = session;
  const bind = owner(session);
  const zone = $derived($recorder?.info.timezone ?? 'UTC');
  const offline = $derived($connection.down);
  const chosen = $derived($mode?.mode ?? 'home');

  // The time is read again when the panel opens, when the mode changes and when a waiting Away begins.
  let now = $state(session.serverNowUs());
  $effect(() => {
    const state = $mode;
    now = session.serverNowUs();
    const at = state && startsAt(state, untrack(() => now));
    if (!at) return;
    const timer = setTimeout(() => { now = session.serverNowUs(); }, Math.max(0, (at - session.serverNowUs()) / 1000) + 50);
    return () => clearTimeout(timer);
  });
  const starts = $derived($mode ? startsAt($mode, now) : null);

  let button = $state<HTMLButtonElement>();
  let panel = $state<HTMLElement | null>(null);
  let open = $state(false);
  let busy = $state(false);
  let failed = $state(false);
  const layer = bodyLayer();
  const MARGIN = 12;
  const WIDTH = 320;
  let placed = $state.raw<{ top: number; right: number; width: number; maxHeight: number } | null>(null);
  const panelId = `home-away-${Math.random().toString(36).slice(2)}`;

  // The camera's bar keeps this place empty, so that its settings are where the grid's are.
  $effect(() => {
    if (where !== 'bar' || !button) return;
    const root = document.documentElement;
    const size = new ResizeObserver(() => root.style.setProperty('--sw-mode-w', `${button?.offsetWidth ?? 0}px`));
    size.observe(button);
    return () => size.disconnect();
  });

  /** Under the button and inside the window; on a phone held upright from the bottom, which its styles do. */
  function measure() {
    if (!button || matchMedia('(width < 600px) and (orientation: portrait)').matches) {
      placed = null;
      return;
    }
    const box = button.getBoundingClientRect();
    const viewport = document.documentElement.clientWidth;
    const width = Math.min(WIDTH, viewport - 2 * MARGIN);
    const right = Math.min(Math.max(MARGIN, viewport - box.right), viewport - MARGIN - width);
    const top = box.bottom + 6;
    placed = { top, right, width, maxHeight: Math.max(160, innerHeight - top - MARGIN) };
  }
  /** Moves the open panel under its button again, wherever that is now. */
  export function place() {
    if (open) measure();
  }
  $effect(() => {
    if (!open) return;
    addEventListener('resize', measure);
    return () => removeEventListener('resize', measure);
  });

  function show() {
    now = session.serverNowUs();
    failed = false;
    measure();
    open = true;
  }
  function close() {
    open = false;
    layer.release();
    button?.focus({ preventScroll: true });
  }
  $effect(() => {
    if (open && panel) untrack(() => panel?.querySelector<HTMLElement>('[aria-checked="true"]')?.focus({ preventScroll: true }));
  });

  async function change(next: HouseMode, start = false) {
    if (busy || offline || !$mode?.can_switch || (next === $mode.mode && !start)) return;
    const mine = bind();
    busy = true;
    failed = false;
    const answer = await session.client.putMode({ mode: next, now: start });
    busy = false;
    // The new mode comes over the connection the camera states come over; this is only whether it was taken.
    if (mine() && !answer.ok) failed = true;
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      if (plainEscape(event)) close();
      return;
    }
    if (['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight'].includes(event.key) && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      const choices = [...panel!.querySelectorAll<HTMLElement>('[role="radio"]')];
      const at = choices.indexOf(document.activeElement as HTMLElement);
      event.preventDefault();
      event.stopPropagation();
      choices[(at + 1) % choices.length]?.focus();
      return;
    }
    if (panel) holdTab(panel, event);
    event.stopPropagation();
  }
</script>

{#snippet icon(path: string)}
  <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={path} /></svg>
{/snippet}

{#if $mode}
  <button type="button" class={where === 'bar' ? 'bar-tool mode-tool' : 'mode-pill'} class:away={chosen === 'away'} class:offline bind:this={button} onclick={show}
    aria-label={offline ? `${modeLabel(chosen)}, ${NOT_CONNECTED.toLowerCase()}` : modeLabel(chosen)} aria-haspopup="dialog" aria-expanded={open}
    disabled={offline} title={offline ? NOT_CONNECTED : `Home and Away: ${modeLabel(chosen)}`} data-home-away={chosen}>
    {@render icon(modeIcon(chosen))}<span class="mode-word">{modeLabel(chosen)}</span>
  </button>
{/if}

{#if open && $mode}
  <div class="layer" class:sheet={!placed} {@attach layer.attach} data-home-away-layer>
    <div class="scrim" role="presentation" onpointerdown={(event) => { event.preventDefault(); close(); }}></div>
    <div class="panel" role="dialog" aria-modal="true" aria-label="Home and Away" tabindex="-1" id={panelId} bind:this={panel} {onkeydown}
      style:top={placed ? `${placed.top}px` : null} style:right={placed ? `${placed.right}px` : null} style:width={placed ? `${placed.width}px` : null}
      style:max-height={placed ? `${placed.maxHeight}px` : null} data-home-away-panel>
      <div role="radiogroup" aria-label="Home or Away" class:dim={offline}>
        {#each MODES as each (each.mode)}
          <button type="button" role="radio" class="choice" class:away={each.mode === 'away'} aria-checked={chosen === each.mode} aria-disabled={offline || !$mode.can_switch || undefined}
            onclick={() => void change(each.mode)} data-mode-choice={each.mode}>
            {@render icon(each.icon)}
            <span class="words"><span class="name">{each.label}</span><span class="about">{each.about} {rulesWords(each.mode, $mode.rules)}</span></span>
            {#if chosen === each.mode}<svg class="ic tick" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.tick} /></svg>{/if}
          </button>
        {/each}
      </div>
      <div class="notes" aria-live="polite">
        {#if offline}
          <p data-mode-note="offline">{NOT_CONNECTED}</p>
        {:else}
          {#if starts !== null}
            <p data-mode-note="starts">{startsWords(starts, zone)}, so you can leave without an alert.
              {#if $mode.can_switch}<button type="button" class="start sw-link" onclick={() => void change('away', true)} data-mode-start>Start Now</button>{/if}</p>
          {/if}
          {#if failed}<p class="bad" data-mode-note="failed">{NOT_SWITCHED}</p>{/if}
        {/if}
        <p class="last" data-mode-note="switched">{switchedWords($mode, now, zone)}{#if !$mode.can_switch}{' '}{NOT_ALLOWED}{/if}</p>
      </div>
    </div>
  </div>
{/if}

<style>
  .mode-pill,
  :global(.window-bar .bar-tool.mode-tool) {
    width: auto;
    gap: var(--sw-2);
    padding: 0 var(--sw-4);
    font: inherit;
    font-weight: var(--sw-weight-semibold);
  }

  .mode-pill {
    display: inline-flex;
    align-items: center;
    min-height: var(--sw-hit-pointer);
    border: 0;
    border-radius: var(--sw-r-pill);
    background: var(--sw-control);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    cursor: pointer;
    touch-action: manipulation;
  }

  .mode-pill:not(:disabled):is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .offline {
    color: var(--sw-text-3);
    cursor: default;
  }

  /* Short of room, the icon alone, as wide as the other tools. */
  :global([data-fit~='mode']) .mode-word {
    display: none;
  }

  :global(.window-bar[data-fit~='mode'] .bar-tool.mode-tool) {
    width: var(--bar-tool);
    padding: 0;
  }

  /* The first tool on a phone held upright, as in the app: the settings are in the tabs there. */
  @media (width < 600px) and (orientation: portrait) {
    :global(.window-bar.topbar .bar-tool.mode-tool) {
      order: -1;
    }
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

  .away:not(.offline) > .ic,
  .tick {
    color: var(--sw-accent-text);
  }

  .layer {
    position: fixed;
    inset: 0;
    z-index: 40;
    color: var(--sw-text);
    font-size: var(--sw-size-small);
  }

  .scrim {
    position: absolute;
    inset: 0;
  }

  .sheet .scrim {
    background: rgb(0 0 0 / 50%);
  }

  .panel {
    position: absolute;
    box-sizing: border-box;
    overflow-y: auto;
    padding: var(--sw-3);
    border-radius: var(--sw-r-card);
    background: var(--sw-chrome);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline);
    text-align: left;
  }

  .sheet .panel {
    right: 0;
    bottom: 0;
    left: 0;
    max-height: calc(100dvh - 48px);
    padding: var(--sw-5) var(--sw-4) calc(var(--sw-5) + env(safe-area-inset-bottom));
    border-radius: 20px 20px 0 0;
  }

  .dim {
    opacity: 0.5;
  }

  .choice {
    display: flex;
    align-items: center;
    gap: var(--sw-5);
    box-sizing: border-box;
    width: 100%;
    min-height: var(--sw-hit-touch);
    padding: var(--sw-3) var(--sw-4);
    border: 0;
    border-radius: var(--sw-r-tile);
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
    touch-action: manipulation;
  }

  .choice[aria-checked='true'] {
    background: var(--sw-raised);
  }

  .choice:not([aria-disabled='true']):is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .choice[aria-disabled='true'] {
    cursor: default;
  }

  .words {
    flex: 1;
    min-width: 0;
  }

  .name,
  .about {
    display: block;
  }

  .name {
    font-weight: var(--sw-weight-semibold);
  }

  .about,
  .notes {
    color: var(--sw-text-2);
  }

  .notes {
    padding: 0 var(--sw-4);
    line-height: 1.45;
  }

  .notes p {
    margin: var(--sw-3) 0;
  }

  .last {
    padding-top: var(--sw-3);
    border-top: 1px solid var(--sw-hairline);
  }

  .start {
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent-text);
    font: inherit;
    font-weight: var(--sw-weight-semibold);
    cursor: pointer;
  }

  .bad {
    color: var(--sw-bad-text);
  }

  @media (pointer: coarse) {
    .mode-pill {
      min-height: var(--sw-hit-touch);
    }

    .start {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
