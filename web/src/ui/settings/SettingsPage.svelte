<!--
  A Settings page: a way back where there is one ("‹ Cameras" above a camera's title; "‹ Settings"
  on a phone), its title, its one-line description, its actions on the right, then its groups. A server page shows the
  banner while the server isn't answering, with its controls dimmed and out of reach; This device's never does.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import { openSheets } from '../SettingsDialog.svelte';
  import OfflineBanner from './OfflineBanner.svelte';
  import type { Section } from './sections';

  let { section, title, description, back, nav, actions, offline, onretry, children }: {
    section: Section['id'] | 'unknown';
    title: string;
    description?: string;
    /** The way back above the title. */
    back?: { readonly href: string; readonly label: string } | null;
    /** Navigation beside the title (the camera stepper): stays on the title's line and stays usable offline. */
    nav?: Snippet;
    actions?: Snippet;
    /** While the server isn't answering (server pages only): when it tries again. */
    offline: { readonly retryAt: number | null } | null;
    onretry: () => void;
    children: Snippet;
  } = $props();
</script>

<article class="page" data-settings-page={section}>
  {#if back}
    <a class="back" href={back.href} data-settings-back>
      <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M12.5 4.5 7 10l5.5 5.5" /></svg>
      <span>{back.label}</span>
    </a>
  {/if}
  <header class="head" class:with-nav={!!nav}>
    <!-- Focus moves here after a navigation that took it away. -->
    <h1 tabindex="-1" data-settings-heading>{title}</h1>
    <!-- Navigation beside the title only uses cached data and local history, so it stays reachable offline like the back link. -->
    {#if nav}<span class="nav">{@render nav()}</span>{/if}
    <!-- The page's write actions are out of reach while the server isn't answering, like the body. -->
    {#if actions}<span class="actions" class:offline={!!offline} inert={!!offline}>{@render actions()}</span>{/if}
  </header>
  {#if description}<p class="description" data-settings-description>{description}</p>{/if}
  {#if offline}
    <OfflineBanner retryAt={offline.retryAt} {onretry} />
  {/if}
  <!-- An open sheet keeps working: it has made everything else inert itself. -->
  <div class="body" class:offline={!!offline} inert={!!offline && $openSheets === 0} data-offline={offline ? '' : undefined} data-settings-body>
    {@render children()}
  </div>
</article>

<style>
  .page {
    max-width: 780px;
    margin: 0 auto;
    padding: 26px var(--sw-8) 72px;
    text-align: left;
  }

  .back {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-1);
    margin: 0 0 var(--sw-4) -6px;
    padding: var(--sw-1) 6px;
    border-radius: 6px;
    color: var(--sw-accent);
    text-decoration: none;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .back:is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .back .ic {
    width: 16px;
    height: 16px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .head {
    display: flex;
    align-items: flex-start;
    gap: var(--sw-6);
  }

  .head.with-nav {
    flex-wrap: nowrap;
  }

  h1 {
    margin: 0;
    font-size: var(--sw-size-large);
    font-weight: var(--sw-weight-semibold);
    letter-spacing: -0.01em;
    color: var(--sw-text);
  }

  .head.with-nav h1 {
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .nav {
    margin-left: auto;
    display: flex;
    flex: none;
  }

  .actions {
    margin-left: auto;
    display: flex;
    gap: var(--sw-4);
    flex: none;
  }

  .description {
    margin: var(--sw-2) 0 0;
    max-width: 620px;
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  /* While the server isn't answering: values stay as last known, controls dimmed (inert keeps them out of reach). */
  .body.offline :global(:is(button, input, select, textarea, [role="radiogroup"], [role="switch"]):not([data-settings-dialog] *)),
  .actions.offline {
    opacity: 0.38;
  }

  @media (max-width: 699px) {
    .page {
      padding: var(--sw-5) var(--sw-6) var(--sw-8);
    }

    h1 {
      font-size: 24px;
    }

    .back {
      min-height: var(--sw-hit-touch);
      padding-right: var(--sw-3);
    }

    .head {
      flex-wrap: wrap;
    }

    .actions {
      margin-left: 0;
    }
  }
</style>
