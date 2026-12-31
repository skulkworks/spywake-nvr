<script lang="ts">
  // The bar along the top of the window, as the Mac app's title bar: the brand on the left, Cameras
  // and Events in the middle of the window, the settings and the screen's tools on the right. One component for both bars, the solid one
  // over the grid, Events and Settings (Frame) and the one over a camera's picture (`over`, CameraTitleBar), so nothing
  // moves by a pixel between them: every size and place is here, and they only say what is in it. The tools
  // (`children`) are `.bar-tool` buttons in `.bar-group`s; one that opens a menu is a `.bar-opener`, with a chevron.
  // What fits is measured (`bar-fit.ts`).
  import { untrack, type Snippet } from 'svelte';
  import { fitBar } from './bar-fit';
  import BrandMark from './BrandMark.svelte';
  import { ICONS } from './grid-icons';

  let {
    bar = $bindable(), over = false, hidden = false, signedOut = false, current = null, events = false, count = null, settings, steps, isOver, onfit, start, children, ...rest
  }: {
    bar?: HTMLElement;
    /** Over a picture: no background of its own, and a press between its controls is the picture's. */
    over?: boolean;
    /** Faded out: nothing in it takes the Tab or a press. */
    hidden?: boolean;
    /** The brand alone, and no link: following it would drop the address carried through sign-in. */
    signedOut?: boolean;
    /** The tab lit; null for neither. */
    current?: 'cameras' | 'events' | null;
    /** The server has events, so there is a tab for them; and today's count of them. */
    events?: boolean;
    count?: number | null;
    settings: { readonly href: string; readonly label: string; readonly current?: boolean };
    /** What it gives up when short of room, first to last, and how it knows (`fitBar`). */
    steps?: readonly string[];
    isOver?: (bar: HTMLElement) => boolean;
    onfit?: (steps: string) => void;
    /** After the brand. */
    start?: Snippet;
    /** The tools, given the settings to put first in their group. */
    children: Snippet<[gear: Snippet]>;
    [attribute: `data-${string}`]: unknown;
  } = $props();

  const tab = $derived(hidden ? -1 : undefined);
  let textSize: HTMLElement;
  $effect(() => untrack(() => fitBar(bar!, textSize, (given) => untrack(() => onfit?.(given)), { steps, over: isOver })));
</script>

<!-- The settings: the first of the tools, in their group, or alone where a screen has none. -->
{#snippet gear()}
  <a class="bar-tool settings-link" href={settings.href} aria-label={settings.label} title={settings.label} aria-current={settings.current ? 'page' : undefined} tabindex={tab}>
    <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.settings} /></svg>
  </a>
{/snippet}

<svelte:element this={over ? 'div' : 'header'} class={['window-bar', over ? 'over' : 'topbar', { hidden }]} bind:this={bar} {...rest}>
  <span class="text-size" aria-hidden="true" bind:this={textSize}></span>
  <div class="side start">
    {#if signedOut}
      <span class="brand"><BrandMark size={20} /><span class="word">Spywake</span></span>
    {:else}
      <a class="brand" href="/" aria-label="Spywake" tabindex={tab}><BrandMark size={20} /><span class="word">Spywake</span></a>
    {/if}
    {@render start?.()}
  </div>
  {#if !signedOut}
    <nav class="topbar-nav" aria-label="Primary">
      <a class="tab" href="/" aria-current={current === 'cameras' ? (over ? 'true' : 'page') : undefined} tabindex={tab}>Cameras</a>
      {#if events}
        <a class="tab" href="/events" aria-current={current === 'events' ? (over ? 'true' : 'page') : undefined} tabindex={tab} data-events-tab={over ? undefined : ''} data-camera-bar-events={over ? '' : undefined}
          >Events{#if count !== null}<span class="count" title="Events today">{' · '}<span data-events-today={over ? undefined : ''}>{count}</span></span>{/if}</a>
      {/if}
    </nav>
  {/if}
  <div class="side end bar-tools">{#if !signedOut}{@render children(gear)}{/if}</div>
</svelte:element>

<style>
  .window-bar {
    /* A tool, one that opens a menu, and the height all of them take a press on. */
    --bar-tool: 36px;
    --bar-opener: 50px;
    --bar-hit: var(--sw-hit-pointer);
    --bar-gap: var(--sw-4);
    box-sizing: border-box;
    min-height: calc(var(--sw-bar-h, var(--sw-bar)) + env(safe-area-inset-top));
    display: grid;
    /* The tabs in the middle of the window, or as near it as the longer side leaves them. */
    grid-template-columns: minmax(max-content, 1fr) auto minmax(max-content, 1fr);
    align-items: center;
    gap: var(--bar-gap);
    padding: env(safe-area-inset-top) max(var(--sw-4), env(safe-area-inset-right)) 0 max(var(--sw-4), env(safe-area-inset-left));
    font-size: var(--sw-size-small);
  }

  /* Its hairline is a shadow, so that it is as high inside as the one over a picture. */
  .topbar {
    position: relative;
    z-index: 20;
    flex: none;
    background: var(--sw-chrome);
    box-shadow: inset 0 -1px 0 var(--sw-hairline);
  }

  .over {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    z-index: 5;
    pointer-events: none;
    transition: opacity var(--sw-t-reveal) var(--sw-ease-out);
  }

  .over > * {
    pointer-events: auto;
  }

  .hidden {
    opacity: 0;
  }

  .hidden > * {
    pointer-events: none;
  }

  .window-bar[data-motion='none'] {
    transition: none;
  }

  /* As wide as four digits of the bar's text: what a text size changed on its own changes. */
  .text-size {
    position: absolute;
    visibility: hidden;
    pointer-events: none;
  }

  .text-size::before {
    content: '0000';
  }

  .side {
    grid-row: 1;
    display: flex;
    align-items: center;
    gap: var(--bar-gap);
    min-width: 0;
  }

  .start {
    grid-column: 1;
    justify-self: start;
  }

  .end {
    grid-column: 3;
    justify-self: end;
  }

  .brand,
  .tab,
  .window-bar :global(.bar-tool) {
    position: relative;
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: var(--bar-hit);
    color: var(--sw-text);
    text-decoration: none;
    white-space: nowrap;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out), color var(--sw-t-micro) var(--sw-ease-out);
  }

  .brand {
    justify-content: flex-start;
    gap: var(--sw-4);
    padding: 0 var(--sw-3);
    margin-left: calc(-1 * var(--sw-1));
    border-radius: var(--sw-r-control);
    font-weight: var(--sw-weight-semibold);
    letter-spacing: 0.01em;
  }

  .brand:is(:hover, :focus-visible) {
    background: var(--sw-lift-glass);
  }

  .topbar-nav {
    grid-area: 1 / 2;
  }

  /* The tabs and each group of tools: a pill 32 high. They light up 2 px inside it. */
  .topbar-nav,
  .window-bar :global(.bar-group) {
    flex: none;
    display: inline-flex;
    border-radius: var(--sw-r-pill);
    background: var(--sw-raised);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .window-bar :global(.bar-group:not(:has(:is(a, button)))) {
    visibility: hidden;
  }

  .tab,
  .window-bar :global(.bar-tool) {
    border: 2px solid transparent;
    border-radius: var(--sw-r-pill);
    background-clip: padding-box;
  }

  .tab {
    padding: 0 14px;
    font-weight: var(--sw-weight-medium);
    font-variant-numeric: tabular-nums;
  }

  .count {
    white-space: pre;
  }

  .window-bar :global(.bar-tool) {
    width: var(--bar-tool);
    padding: 0;
    background-color: transparent;
    cursor: pointer;
  }

  .window-bar :global(.bar-opener) {
    width: var(--bar-opener);
    gap: var(--sw-1);
  }

  .window-bar :global(.bar-tool.off) {
    color: var(--sw-text-2);
  }

  .window-bar :global(.bar-tool:is([aria-pressed='true'], .on)) {
    color: var(--sw-accent-text);
  }

  .window-bar :global(.bar-tool:disabled) {
    color: var(--sw-text-3);
    cursor: default;
  }

  .window-bar :global(.bar-tool[aria-current]),
  .tab[aria-current] {
    background-color: var(--sw-control-hover);
  }

  .window-bar .tab:is(:hover, :focus-visible),
  .window-bar :global(.bar-group .bar-tool:not(:disabled):is(:hover, :focus-visible)),
  .window-bar :global(.bar-group .bar-tool[aria-expanded='true']) {
    background-color: var(--sw-lift-glass);
    background-image: none;
  }

  .window-bar :global(.bar-group .bar-tool[aria-current]:is(:hover, :focus-visible)),
  .window-bar .tab[aria-current]:is(:hover, :focus-visible) {
    background-color: var(--sw-chosen-hover);
    background-image: none;
  }

  .ic,
  .window-bar :global(.bar-tool .ic) {
    width: 20px;
    height: 20px;
    flex: none;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .window-bar[data-fit~='brand'] .word,
  .window-bar[data-fit~='count'] .count,
  .window-bar[data-fit~='ship'] .brand {
    display: none;
  }

  @media (height <= 500px) and (orientation: landscape) {
    .topbar {
      --sw-bar-h: 36px;
    }
  }

  @media (pointer: coarse) {
    .window-bar {
      --bar-tool: var(--sw-hit-touch);
      --bar-opener: 58px;
      --bar-hit: var(--sw-hit-touch);
      --bar-inset: calc((var(--sw-hit-touch) - var(--sw-hit-pointer)) / 2);
    }

    .brand {
      min-width: var(--bar-hit);
    }

    /* Everything takes a finger over the bar's whole height, and is drawn as high as for a mouse. */
    .topbar-nav,
    .window-bar :global(.bar-group),
    .tab,
    .window-bar :global(.bar-tool) {
      position: relative;
      isolation: isolate;
      border: 0;
      background: none;
      box-shadow: none;
    }

    .topbar-nav::before,
    .window-bar :global(.bar-group::before),
    .tab::before,
    .window-bar :global(.bar-tool::before) {
      content: '';
      position: absolute;
      inset: var(--bar-inset) 0;
      z-index: -1;
      border-radius: var(--sw-r-pill);
    }

    .tab::before,
    .window-bar :global(.bar-tool::before) {
      inset: calc(var(--bar-inset) + 2px) 2px;
    }

    .topbar-nav::before,
    .window-bar :global(.bar-group::before) {
      background: var(--sw-raised);
      box-shadow: inset 0 0 0 1px var(--sw-hairline);
    }

    .window-bar :global(.bar-group .bar-tool[aria-current]),
    .window-bar .tab:is(:hover, :focus-visible, [aria-current]),
    .window-bar :global(.bar-group .bar-tool:not(:disabled):is(:hover, :focus-visible)),
    .window-bar :global(.bar-group .bar-tool[aria-expanded='true']) {
      background: none;
    }

    .tab:is(:hover, :focus-visible)::before,
    .window-bar :global(.bar-tool:not(:disabled):is(:hover, :focus-visible)::before),
    .window-bar :global(.bar-tool[aria-expanded='true']::before) {
      background: var(--sw-lift-glass);
    }

    .window-bar :global(.bar-tool[aria-current]::before),
    .tab[aria-current]::before {
      background: var(--sw-control-hover);
    }

    .window-bar :global(.bar-tool[aria-current]:is(:hover, :focus-visible)::before),
    .tab[aria-current]:is(:hover, :focus-visible)::before {
      background: var(--sw-chosen-hover);
    }
  }

  /* In the slim bar of a phone on its side they are 32 high, and take a finger 44 px high, past the bar's lower edge. */
  @media (height <= 500px) and (orientation: landscape) and (pointer: coarse) {
    .topbar {
      --bar-hit: var(--sw-hit-pointer);
      --bar-inset: 0px;
    }

    .topbar :is(.brand, .tab)::after,
    .topbar :global(.bar-tool::after) {
      content: '';
      position: absolute;
      inset: -2px 0 auto;
      height: var(--sw-hit-touch);
    }
  }

  /* A phone held upright has the tabs and the settings in the bar at the bottom (Frame), and room for the tools alone. */
  @media (width < 600px) and (orientation: portrait) {
    .topbar {
      display: flex;
      gap: var(--sw-2);
    }

    .topbar .start,
    .topbar :global(.bar-group) {
      display: contents;
    }

    /* Plain icons: there is no room for groups. */
    .topbar :global(.bar-group) {
      background: none;
      box-shadow: none;
    }

    .topbar :global(.bar-group::before) {
      content: none;
    }

    .topbar .end {
      flex: none;
      margin-left: auto;
      gap: var(--sw-1);
    }

    .topbar .end:not(:has(:global(button))) {
      display: none;
    }

    .topbar .topbar-nav,
    .topbar :global(.settings-link) {
      display: none;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .over,
    .window-bar a,
    .window-bar :global(.bar-tool) {
      transition: none;
    }
  }
</style>
