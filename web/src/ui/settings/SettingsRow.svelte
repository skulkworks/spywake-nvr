<!--
  One Settings row: its title, its help in a quieter line, and its control on the right,
  with the source of its value beside the control when it has one; a row that opens something is a link ending in a
  chevron. Below 700 px the control goes under the title when the row is too narrow for both. A row search can find
  carries its ID (`id`, `data-settings-row`); the line of its last write goes under it.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import RowLine from './RowLine.svelte';
  import type { RowLine as Line } from './lines';

  let { id, title, badge, help, detail, control, source, href, line, onlineaction, dim = false, stack = false }: {
    /** The row's ID for search (`SearchRow.id`) and tests. */
    id?: string;
    title: string;
    /** Beside the title: a small tag such as a person's role. */
    badge?: Snippet;
    help?: string;
    /** Secondary quiet detail line under `help` (e.g. stored figures). */
    detail?: Snippet;
    /** The control on the right: a switch, a pop-up menu, a number field, a button. */
    control?: Snippet;
    /** Where the value comes from, beside the control: "Default", a preset's name, or own value with Use default. */
    source?: Snippet;
    /** A row that opens a page: a link with a chevron. */
    href?: string;
    line?: Line | null;
    onlineaction?: (kind: NonNullable<Line['action']>['kind']) => void;
    /** Quieter: a row that doesn't apply now. */
    dim?: boolean;
    /** On a phone, the control takes the whole width under the title. */
    stack?: boolean;
  } = $props();
</script>

{#snippet body()}
  <span class="label">
    <span class="title">{title}{#if badge}{@render badge()}{/if}</span>
    {#if help}<span class="help">{help}</span>{/if}
    {#if detail}{@render detail()}{/if}
    {#if line}<RowLine {line} onaction={onlineaction} />{/if}
  </span>
  {#if source || control}
    <span class="control">
      {#if source}<span class="source">{@render source()}</span>{/if}
      {#if control}{@render control()}{/if}
    </span>
  {/if}
  {#if href}
    <svg class="chevron" viewBox="0 0 20 20" aria-hidden="true"><path d="M8 5l5 5-5 5" /></svg>
  {/if}
{/snippet}

{#if href}
  <a class="row link" class:dim class:stack {href} data-settings-row={id}>{@render body()}</a>
{:else}
  <div class="row" class:dim class:stack data-settings-row={id}>{@render body()}</div>
{/if}

<style>
  .row {
    display: flex;
    align-items: center;
    gap: var(--sw-6);
    min-height: 48px;
    padding: 10px var(--sw-6);
    position: relative;
    color: var(--sw-text);
    text-decoration: none;
    scroll-margin: var(--sw-9);
  }

  .row + :global(.row) {
    border-top: 1px solid var(--sw-hairline);
  }

  .link {
    cursor: pointer;
  }

  .link:is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .label {
    flex: 1;
    min-width: 0;
  }

  .title,
  .help {
    display: block;
  }

  .title {
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .help {
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .dim .title,
  .dim .help {
    color: var(--sw-text-3);
  }

  .control {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
  }

  .source {
    font-size: 11.5px;
    color: var(--sw-text-3);
    white-space: nowrap;
  }

  .chevron {
    width: 16px;
    height: 16px;
    flex: none;
    fill: none;
    stroke: var(--sw-text-3);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* Search opened the page here: a brief wash. */
  .row:global([data-found]) {
    animation: found 2.4s var(--sw-ease-out);
  }

  @keyframes found {
    0%,
    40% {
      background: var(--sw-accent-tint);
    }

    100% {
      background: transparent;
    }
  }

  @media (max-width: 699px) {
    .row {
      flex-wrap: wrap;
      gap: var(--sw-4) var(--sw-5);
      padding: 11px 14px;
    }

    /* The title and help keep a readable width: a control too wide to sit beside them goes under them instead of
       squeezing the help to a word a line. */
    .label {
      flex-basis: 160px;
    }

    .control {
      max-width: 100%;
      margin-left: auto;
    }

    /* A menu as wide as its longest choice is cut off with an ellipsis, not by the edge of the row. */
    .control :global(select) {
      min-width: 0;
      max-width: 100%;
      text-overflow: ellipsis;
    }

    .stack .control {
      width: 100%;
      margin-left: 0;
    }
  }

  @media (pointer: coarse) {
    .row {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
