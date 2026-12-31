<script lang="ts" module>
  export type MenuItem = {
    readonly id: string;
    readonly label: string;
    /** The icon's path, on a 20 × 20 box (`grid-icons.ts`). */
    readonly icon: string;
    /** Its key, shown at the end of the row. */
    readonly key?: string;
    readonly disabled?: boolean;
    /** It opens another menu in this one's place, and says so with a chevron. */
    readonly opens?: boolean;
    /** Given, the entry is a switch and shows a tick while on. */
    readonly checked?: boolean;
    /** Starts a new group: a line is drawn above it. */
    readonly group?: boolean;
    readonly run: () => void;
  };
</script>

<script lang="ts">
  // A small menu of actions over everything on the page: a tile's right-click menu, and the grid's tools on a phone.
  // Placed at a point (`at.x` its left edge, or its right edge with `at.end`) and kept inside the window. While it is
  // open every key is its own: the arrows, Home and End move through it, Enter chooses, Esc or a press outside closes
  // it and gives the focus back to `opener`. An entry that can't be chosen now still takes the focus, so it can be read
  // and the menu always has the keys.
  import { ICONS } from './grid-icons';
  import { plainEscape } from './keys';
  import { holdTab, inertOutside } from './modal-focus';

  let { label, items, at, opener = null, onclose, ...rest }: {
    /** What a screen reader calls the menu. */
    label: string;
    items: readonly MenuItem[];
    at: { readonly x: number; readonly y: number; readonly end?: boolean };
    opener?: HTMLElement | null;
    onclose: () => void;
    /** A name for tests, such as `data-tile-menu`. */
    [key: `data-${string}`]: unknown;
  } = $props();

  let panel: HTMLElement;
  let size = $state({ width: 0, height: 0 });
  let room = $state({ width: innerWidth, height: innerHeight });
  /** The space it keeps from the window's edges. */
  const MARGIN = 8;
  const inside = (wanted: number, length: number, whole: number) => Math.max(MARGIN, Math.min(wanted, whole - length - MARGIN));
  const left = $derived(inside(at.end ? at.x - size.width : at.x, size.width, room.width));
  const top = $derived(inside(at.y, size.height, room.height));

  let releaseBackground = () => {};
  function onBody(node: HTMLElement) {
    document.body.append(node);
    let undo: (() => void) | null = inertOutside(node);
    releaseBackground = () => { undo?.(); undo = null; };
    const measure = () => { size = { width: panel.offsetWidth, height: panel.offsetHeight }; };
    measure();
    // A camera added, renamed or hidden meanwhile changes its size.
    const sized = new ResizeObserver(measure);
    sized.observe(panel);
    panel.focus({ preventScroll: true });
    const release = releaseBackground;
    return () => {
      sized.disconnect();
      release();
      node.remove();
    };
  }

  function close() {
    releaseBackground();
    opener?.focus({ preventScroll: true });
    onclose();
  }

  function choose(item: MenuItem) {
    if (item.disabled) return;
    close();
    item.run();
  }

  function onKeydown(event: KeyboardEvent) {
    event.stopPropagation();
    if (event.key === 'Escape') {
      event.preventDefault();
      if (plainEscape(event)) close();
      return;
    }
    if (event.isComposing || holdTab(panel, event)) return;
    if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || !['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
    event.preventDefault();
    const buttons = [...panel.querySelectorAll<HTMLElement>('button')];
    const now = buttons.indexOf(document.activeElement as HTMLElement);
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1
      : event.key === 'ArrowDown' ? (now + 1) % buttons.length : (Math.max(now, 0) - 1 + buttons.length) % buttons.length;
    buttons[next]?.focus({ preventScroll: true });
  }
</script>

<svelte:window onresize={() => { room = { width: innerWidth, height: innerHeight }; }} />

<div class="layer" {@attach onBody}>
  <div class="scrim" role="presentation" onpointerdown={(event) => { event.preventDefault(); close(); }} oncontextmenu={(event) => event.preventDefault()}></div>
  <div class="menu" role="menu" aria-label={label} tabindex="-1" bind:this={panel} onkeydown={onKeydown}
    oncontextmenu={(event) => event.preventDefault()} style:left="{left}px" style:top="{top}px" {...rest}>
    {#each items as item (item.id)}
      {#if item.group}<div class="line" role="separator"></div>{/if}
      <button type="button" class="item" role={item.checked === undefined ? 'menuitem' : 'menuitemcheckbox'} aria-checked={item.checked}
        aria-haspopup={item.opens ? 'menu' : undefined} aria-disabled={item.disabled || undefined} data-menu-item={item.id} onclick={() => choose(item)}
        onpointermove={(event) => { if (event.pointerType === 'mouse') event.currentTarget.focus({ preventScroll: true }); }}>
        <svg viewBox="0 0 20 20" aria-hidden="true"><path d={item.icon} /></svg>
        <span class="label">{item.label}</span>
        {#if item.checked}<svg viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.tick} /></svg>
        {:else if item.opens}<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M8 5.5 12.5 10 8 14.5" /></svg>
        {:else if item.key}<kbd aria-hidden="true">{item.key}</kbd>{/if}
      </button>
    {/each}
  </div>
</div>

<style>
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

  .menu {
    position: absolute;
    min-width: 200px;
    max-width: calc(100vw - 16px);
    max-height: calc(100dvh - 16px);
    overflow-y: auto;
    padding: var(--sw-2);
    border-radius: var(--sw-r-card);
    background: var(--sw-chrome);
    box-shadow: var(--sw-shadow-panel), inset 0 0 0 1px var(--sw-hairline);
  }

  .line {
    height: 1px;
    margin: var(--sw-2) var(--sw-4);
    background: var(--sw-hairline);
  }

  .item {
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    width: 100%;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 0;
    border-radius: var(--sw-r-tile);
    background: transparent;
    font: inherit;
    text-align: left;
    white-space: nowrap;
    cursor: pointer;
    touch-action: manipulation;
  }

  /* The keyboard's place and the pointer's look the same; the pointer takes the focus with it, so only one row lights. */
  .item:focus {
    background: var(--sw-control-hover);
  }

  .item[aria-disabled='true'] {
    color: var(--sw-text-3);
    cursor: default;
  }

  .label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  svg {
    flex: none;
    width: 16px;
    height: 16px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  kbd {
    color: var(--sw-text-3);
    font: inherit;
    font-size: var(--sw-size-caption);
  }

  @media (pointer: coarse) {
    .item {
      min-height: var(--sw-hit-touch);
    }

    /* A finger has no keys to press. */
    kbd { display: none; }
  }
</style>
