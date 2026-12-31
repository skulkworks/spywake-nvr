<!--
  A group of Settings rows: its title in small capitals with an optional action on the right,
  the rows in one rounded group, and an optional footnote under it.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';

  let { title, action, footnote, children, name }: {
    title?: string;
    /** The group's action on the right of its title, such as "Copy to Other Cameras…". */
    action?: Snippet;
    footnote?: Snippet | string;
    children: Snippet;
    /** The group's name for the page's tests (`data-settings-group`). */
    name?: string;
  } = $props();
</script>

<section class="group" data-settings-group={name}>
  {#if title || action}
    <div class="head">
      {#if title}<h2>{title}</h2>{/if}
      {#if action}<span class="action">{@render action()}</span>{/if}
    </div>
  {/if}
  <div class="rows">{@render children()}</div>
  {#if footnote}
    <p class="foot">{#if typeof footnote === 'string'}{footnote}{:else}{@render footnote()}{/if}</p>
  {/if}
</section>

<style>
  .group {
    margin-top: var(--sw-7);
  }

  .head {
    display: flex;
    align-items: baseline;
    gap: var(--sw-3);
    margin: 0 var(--sw-2) var(--sw-3);
  }

  h2 {
    margin: 0;
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--sw-text-3);
  }

  .action {
    margin-left: auto;
    font-size: var(--sw-size-caption);
  }

  .rows {
    background: var(--sw-chrome);
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-card);
    overflow: hidden;
  }

  .foot {
    margin: var(--sw-3) var(--sw-2) 0;
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-3);
  }
</style>
