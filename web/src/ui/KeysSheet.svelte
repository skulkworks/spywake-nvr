<!--
  The cheat sheet ("Keyboard and the cheat sheet"): every key from the key table (`keys.ts`),
  the sections for the screen the person is on highlighted and first. `?` opens it anywhere and closes it, Esc closes
  it; the button in Settings → This device and the camera's ⋯ menu open it too (`keysSheetOpen`). It is a modal sheet with
  the settings dialog's focus rules: everything outside it is inert while it is up, Tab stays inside, and the focus
  goes back to where it was when it closes. While it is open no key reaches the screen behind it: its listener runs
  first, on the window, and keeps every key from the page (a key's own default, such as scrolling the sheet or pressing
  its close button, still happens). Centred on a wide screen, a sheet from the bottom on a phone.
-->
<script lang="ts">
  import { get } from 'svelte/store';
  import { focusFirst, holdTab, inertOutside } from './modal-focus';
  import { displayKey, keysSheetOpen, plainEscape, sheetKey, sheetSections, takeKeysSheetOpener, type KeyPlace } from './keys';
  import { applePlatform } from './picture-gestures';
  import { useSession } from './session-context';

  let { place, events }: {
    /** Where the person is: its sections come first, highlighted. */
    place: KeyPlace;
    /** The server has events: their keys are listed. */
    events: boolean;
  } = $props();

  const session = useSession();
  const apple = applePlatform();
  const sections = $derived(sheetSections(place, events));

  let layer: HTMLElement | undefined = $state();
  let dialog: HTMLElement | undefined = $state();
  /** Undoes what the open sheet made inert, once. */
  let release: (() => void) | null = null;
  /** The sheet closed because the session ended: the focus is the signed-out sheet's, not given back. */
  let yielded = false;
  /** Esc closed the sheet and is still held: its repeats are the sheet's too, so one press closes one layer. */
  let escapeHeld = false;

  function close() {
    keysSheetOpen.set(false);
  }

  /** On the body, above every layer of the page: one already open (the camera switcher) has made the page inert. */
  function onBody(node: HTMLElement) {
    document.body.appendChild(node);
    return () => node.remove();
  }

  // The session ends while the sheet is open: it closes at once, before the screen behind turns inert for the
  // signed-out sheet (a store subscriber runs as the state changes), so that sheet alone has the focus and the keys.
  $effect(() => session.subscribe((state) => {
    if (state.phase !== 'ended' || !get(keysSheetOpen)) return;
    yielded = true;
    release?.();
    release = null;
    close();
  }));

  // `?` anywhere (not typed into a field), Esc and Tab while open; every other key kept from the page while open.
  $effect(() => {
    const onKey = (event: KeyboardEvent) => {
      // Signed out over the screen: that sheet has every key.
      if (session.current.phase === 'ended') return;
      if (escapeHeld && event.key === 'Escape' && event.repeat) {
        event.preventDefault();
        event.stopPropagation();
        return;
      }
      escapeHeld = false;
      const target = event.target instanceof Element ? event.target : null;
      const open = $keysSheetOpen;
      if (sheetKey(event, target)) {
        event.preventDefault();
        event.stopPropagation();
        if (!open) takeKeysSheetOpener();
        keysSheetOpen.set(!open);
        return;
      }
      if (!open) return;
      event.stopPropagation();
      if (plainEscape(event)) {
        event.preventDefault();
        escapeHeld = true;
        close();
      } else if (dialog) holdTab(dialog, event);
    };
    const onKeyUp = (event: KeyboardEvent) => { if (event.key === 'Escape') escapeHeld = false; };
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('keyup', onKeyUp, true);
    return () => {
      window.removeEventListener('keydown', onKey, true);
      window.removeEventListener('keyup', onKeyUp, true);
    };
  });

  $effect(() => {
    if (!layer || !dialog) return;
    const opener = takeKeysSheetOpener();
    const back = opener ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    const restore = inertOutside(layer);
    let done = false;
    release = () => {
      if (done) return;
      done = true;
      restore();
    };
    // The sheet itself takes the focus, so the arrows and the page keys scroll it; Tab reaches the close button.
    dialog.focus({ preventScroll: true });
    if (document.activeElement !== dialog) focusFirst(dialog);
    return () => {
      release?.();
      release = null;
      if (yielded) {
        yielded = false;
        return;
      }
      if (back?.isConnected && back !== document.body && !back.hasAttribute('disabled') && !back.closest('[inert]')) {
        back.focus({ preventScroll: true });
        if (document.activeElement === back) return;
      }
      const timeline = document.querySelector<HTMLElement>('[data-camera-screen] [data-timeline-button]');
      if (timeline && !timeline.hasAttribute('disabled') && !timeline.closest('[inert]')) {
        timeline.focus({ preventScroll: true });
        if (document.activeElement === timeline) return;
      }
      const main = document.querySelector<HTMLElement>('main[data-screen]');
      if (main && !main.closest('[inert]')) {
        main.tabIndex = -1;
        main.focus({ preventScroll: true });
      }
    };
  });
</script>

{#if $keysSheetOpen}
  <div class="layer" bind:this={layer} {@attach onBody} role="presentation" data-keys-layer>
    <button type="button" class="scrim" tabindex="-1" aria-label="Close" onclick={close}></button>
    <div class="sheet" role="dialog" aria-modal="true" aria-labelledby="keys-sheet-title" tabindex="-1" bind:this={dialog} data-keys-sheet>
      <header class="head">
        <h2 class="title" id="keys-sheet-title">Keyboard shortcuts</h2>
        <button type="button" class="close" aria-label="Close" title="Close (Esc)" onclick={close} data-keys-close>
          <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M5 5l10 10M15 5 5 15" /></svg>
        </button>
      </header>
      <p class="sub">
        <kbd>?</kbd> opens and closes this. Keys never act while you type in a field.
        <span class="touch">For a keyboard connected to this phone or tablet.</span>
      </p>
      <div class="cols">
        {#each sections as { section, current } (section.screen)}
          <section class="section" class:here={current} data-keys-section={section.screen} data-keys-current={current ? '' : undefined}
            aria-labelledby="keys-{section.screen}">
            <h3 id="keys-{section.screen}">{section.title}{#if current}<span class="badge">This screen</span>{/if}</h3>
            <p class="rule">{section.rule}</p>
            <dl>
              {#each section.entries as entry (entry.id)}
                <div class="row" data-keys-entry={entry.id}>
                  <dt>{#each entry.keys as key, i (i)}<kbd>{displayKey(key, apple)}</kbd>{/each}</dt>
                  <dd>{entry.action}{#if entry.not}<span class="not">Not: {entry.not.charAt(0).toLowerCase() + entry.not.slice(1)}</span>{/if}</dd>
                </div>
              {/each}
            </dl>
          </section>
        {/each}
      </div>
    </div>
  </div>
{/if}

<style>
  .layer {
    position: fixed;
    inset: 0;
    z-index: 70;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .scrim {
    position: absolute;
    inset: 0;
    border: 0;
    background: var(--sw-scrim);
  }

  .sheet {
    position: relative;
    width: min(calc(100% - 2 * var(--sw-6)), 1080px);
    max-height: calc(100dvh - 2 * var(--sw-6));
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: var(--sw-6);
    border-radius: var(--sw-r-panel);
    background: var(--sw-chrome);
    box-shadow: var(--sw-shadow-panel);
    color: var(--sw-text);
    text-align: left;
  }

  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-4);
  }

  .title {
    margin: 0;
    font-size: var(--sw-size-large);
    font-weight: var(--sw-weight-semibold);
  }

  .close {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: none;
    width: var(--sw-hit-pointer);
    height: var(--sw-hit-pointer);
    padding: 0;
    border: 0;
    border-radius: var(--sw-r-control);
    background: transparent;
    color: var(--sw-text-2);
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out), color var(--sw-t-micro) var(--sw-ease-out);
  }

  .close:is(:hover, :focus-visible) {
    color: var(--sw-text);
  }

  .ic {
    width: 20px;
    height: 20px;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
  }

  @media (pointer: coarse) {
    .close {
      width: var(--sw-hit-touch);
      height: var(--sw-hit-touch);
    }
  }

  .sub {
    margin: var(--sw-2) 0 var(--sw-5);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .touch {
    display: none;
  }

  @media (hover: none) and (pointer: coarse) {
    .touch {
      display: inline;
    }
  }

  .cols {
    column-width: 300px;
    column-gap: var(--sw-6);
  }

  .section {
    break-inside: avoid;
    margin: 0 0 var(--sw-5);
    padding: var(--sw-4);
    border-radius: var(--sw-r-card);
    border: 1px solid transparent;
  }

  .section.here {
    background: var(--sw-raised);
    border-color: var(--sw-accent-tint);
    box-shadow: inset 3px 0 0 var(--sw-accent);
  }

  h3 {
    display: flex;
    align-items: center;
    gap: var(--sw-3);
    margin: 0;
    font-size: var(--sw-size-body);
    font-weight: var(--sw-weight-semibold);
  }

  .badge {
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
  }

  .rule {
    margin: var(--sw-1) 0 var(--sw-3);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  dl {
    margin: 0;
  }

  .row {
    display: grid;
    grid-template-columns: minmax(84px, auto) 1fr;
    gap: var(--sw-4);
    padding: 3px 0;
  }

  dt {
    display: flex;
    flex-wrap: wrap;
    align-content: flex-start;
    gap: 3px;
  }

  dd {
    margin: 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
    line-height: 1.45;
  }

  .not {
    display: block;
    color: var(--sw-text-3);
  }

  kbd {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 22px;
    height: 22px;
    padding: 0 5px;
    border-radius: 5px;
    border: 1px solid var(--sw-hairline);
    border-bottom-width: 2px;
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  .sub kbd {
    height: 18px;
    min-width: 18px;
  }

  /* A phone: a sheet from the bottom edge, one column. */
  @media (max-width: 599px) {
    .layer {
      align-items: flex-end;
    }

    .sheet {
      width: 100%;
      max-height: 85dvh;
      padding: var(--sw-5) var(--sw-5) max(var(--sw-5), env(safe-area-inset-bottom));
      border-radius: var(--sw-r-sheet) var(--sw-r-sheet) 0 0;
    }

    .section {
      padding: var(--sw-3);
    }
  }
</style>
