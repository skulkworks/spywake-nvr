<!--
  The Settings sidebar: search at the top, then This server's sections and This device's,
  each with its icon, its count and its dot. While something is typed the sections give way to what search finds,
  and Enter opens the first. On a phone it is the Settings page itself: a large title, search, and the sections as a
  grouped list with chevrons. ↑ and ↓ move through the sections.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import { navigate } from '../router';
  import { LICENCE_URL, SOURCE_URL } from '../source';
  import { attentionWords, NO_ATTENTION, searchSettings, type Attention, type SearchHit, type Section, type SectionId } from './sections';

  let { sections, capabilities = [], current, attention, root = false, status = null, onstep }: {
    /** The sections this person sees, in order. */
    sections: readonly Section[];
    /** The server's capabilities: search offers a row whose control needs one only with it. */
    capabilities?: readonly string[];
    /** The section shown now, marked in the list. */
    current: SectionId | null;
    attention: ReadonlyMap<SectionId, Attention>;
    /** On a phone: the Settings page itself. */
    root?: boolean;
    /** On a phone's list: the line under the title ("Checking your access…", or why admin sections went). */
    status?: Snippet | null;
    /** ↑ or ↓ is moving to the section at `href`. */
    onstep?: (href: string) => void;
  } = $props();

  let query = $state('');
  let input: HTMLInputElement | undefined = $state();
  const hits = $derived(searchSettings(query, sections, capabilities));
  // This device's part has no heading: its first item is This device itself, which stands on its own.
  const parts = $derived([
    { id: 'server', label: 'This server', sections: sections.filter((section) => section.part === 'server') },
    { id: 'device', label: null, sections: sections.filter((section) => section.part === 'device') },
  ].filter((part) => part.sections.length));

  /** Focuses search: / or ⌘F on the Settings screen. */
  export function focusSearch() {
    input?.focus();
    input?.select();
  }

  const hitHref = (hit: SearchHit) => `/settings/${hit.section.id}` + (hit.row ? `?row=${encodeURIComponent(hit.row.id)}` : '');

  function onsearchkey(event: KeyboardEvent) {
    // Unmodified only, and never while composing: an IME's Enter commits its text.
    if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.isComposing) return;
    if (event.key === 'Escape' && query) {
      event.preventDefault();
      event.stopPropagation();
      query = '';
    } else if (event.key === 'Enter' && hits.length) {
      event.preventDefault();
      const href = hitHref(hits[0]);
      query = '';
      navigate(href);
    }
  }

  function onnavkey(event: KeyboardEvent) {
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    // Unmodified only, and not while composing; held, the arrows repeat, as in any list.
    if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.isComposing) return;
    const nav = (event.currentTarget as HTMLElement).closest('nav');
    const items = [...(nav?.querySelectorAll<HTMLAnchorElement>('a[data-settings-link]') ?? [])];
    const at = items.indexOf(document.activeElement as HTMLAnchorElement);
    if (at === -1) return;
    event.preventDefault();
    const next = items[Math.min(items.length - 1, Math.max(0, at + (event.key === 'ArrowDown' ? 1 : -1)))];
    const href = next.getAttribute('href')!;
    next.focus();
    onstep?.(href);
    navigate(href);
  }
</script>

<div class="side" class:root data-settings-sidebar data-settings-root={root ? '' : undefined}>
  {#if root}<h1 tabindex="-1">Settings</h1>{/if}
  {#if root && status}{@render status()}{/if}
  <div class="search">
    <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><circle cx="9" cy="9" r="5" /><path d="M12.8 12.8 16.5 16.5" /></svg>
    <input
      bind:this={input}
      bind:value={query}
      type="search"
      placeholder="Search settings"
      aria-label="Search settings"
      autocomplete="off"
      spellcheck="false"
      data-settings-search
      onkeydown={onsearchkey}
    />
  </div>
  {#if query.trim()}
    <div class="results" role="region" aria-label="What search found" data-search-results>
      {#if hits.length}
        <ul>
          {#each hits as hit (hit.section.id + '/' + (hit.row?.id ?? ''))}
            <li>
              <a href={hitHref(hit)} data-search-hit onclick={() => { query = ''; }}>
                <span class="hit-title">{hit.row?.title ?? hit.section.label}</span>
                <span class="hit-where">{hit.row ? hit.section.label : hit.section.description}</span>
              </a>
            </li>
          {/each}
        </ul>
      {:else}
        <p class="none">No settings match “{query.trim()}”.</p>
      {/if}
    </div>
  {:else}
    <nav aria-label="Settings" data-settings-nav>
      {#each parts as part (part.id)}
        {#if part.label}<h2>{part.label}</h2>{/if}
        <div class="list" class:untitled={!part.label} data-settings-part={part.id}>
          {#each part.sections as section (section.id)}
            {@const seen = attention.get(section.id) ?? NO_ATTENTION}
            <a
              href="/settings/{section.id}"
              aria-current={!root && current === section.id ? 'page' : undefined}
              data-settings-link={section.id}
              onkeydown={onnavkey}
            >
              <svg class="ic" viewBox="0 0 20 20" aria-hidden="true">{@html section.icon}</svg>
              <span class="label">{section.label}</span>
              {#if seen.count !== null}<span class="count" data-attention-count>{seen.count}</span>{/if}
              {#if seen.level !== 'none'}<span class="dot {seen.level}" data-attention-dot={seen.level}></span>{/if}
              {#if seen.level !== 'none'}<span class="said">{attentionWords({ count: null, level: seen.level })}</span>{/if}
              <svg class="chevron" viewBox="0 0 20 20" aria-hidden="true"><path d="M8 5l5 5-5 5" /></svg>
            </a>
          {/each}
        </div>
      {/each}
    </nav>
    <!-- Here and not on the Server page, which only an admin sees: it is for everybody who uses the server. -->
    <p class="source" data-source-note>
      Spywake is free software. <a class="sw-link" href={SOURCE_URL} target="_blank" rel="noopener noreferrer">Source code</a>
      and <a class="sw-link" href={LICENCE_URL} target="_blank" rel="noopener noreferrer">licence</a>
    </p>
  {/if}
</div>

<style>
  .side {
    width: 252px;
    flex: none;
    overflow: auto;
    padding: 14px 10px var(--sw-7);
    background: var(--sw-chrome);
    border-right: 1px solid var(--sw-hairline);
    text-align: left;
  }

  .search {
    position: relative;
    margin: 0 var(--sw-1) 10px;
  }

  .search input {
    width: 100%;
    height: 30px;
    padding: 0 10px 0 30px;
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
  }

  .search input::placeholder {
    color: var(--sw-text-3);
  }

  .search .ic {
    position: absolute;
    left: 8px;
    top: 7px;
    width: 16px;
    height: 16px;
    color: var(--sw-text-3);
  }

  .ic {
    width: 18px;
    height: 18px;
    flex: none;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  h1 {
    display: none;
  }

  h2 {
    margin: 14px 10px var(--sw-2);
    font-size: 11px;
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--sw-text-3);
  }

  .list {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  /* A part with no heading keeps the space between it and the part above. */
  .list.untitled {
    margin-top: 20px;
  }

  .list a {
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: var(--sw-hit-pointer);
    padding: 0 10px;
    border-radius: 7px;
    color: var(--sw-text-2);
    text-decoration: none;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    touch-action: manipulation;
  }

  .list a:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .list a[aria-current="page"] {
    background: var(--sw-raised);
    color: var(--sw-text);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .list a[aria-current="page"]:is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .list a[aria-current="page"] .ic {
    color: var(--sw-accent);
  }

  .label {
    flex: 1;
    min-width: 0;
  }

  .count {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
    font-variant-numeric: tabular-nums;
  }

  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--sw-slow);
  }

  .dot.red {
    background: var(--sw-bad);
  }

  .said {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
  }

  .chevron {
    display: none;
    width: 16px;
    height: 16px;
    flex: none;
    fill: none;
    stroke: var(--sw-text-3);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .results ul {
    margin: var(--sw-2) 0 0;
    padding: 0;
    list-style: none;
  }

  .results a {
    display: block;
    padding: var(--sw-3) 10px;
    border-radius: 7px;
    color: var(--sw-text);
    text-decoration: none;
  }

  .results a:is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .hit-title,
  .hit-where {
    display: block;
  }

  .hit-title {
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .hit-where {
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  .source {
    margin: 28px 10px 0;
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-3);
  }

  .none {
    margin: var(--sw-5) 10px;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  @media (pointer: coarse) {
    .list a {
      min-height: var(--sw-hit-touch);
    }
  }

  /* A phone: the Settings page itself, a grouped list. */
  .root {
    width: 100%;
    border: 0;
    background: var(--sw-base);
    padding: var(--sw-5) var(--sw-6) var(--sw-7);
  }

  .root h1 {
    display: block;
    margin: 6px var(--sw-2) var(--sw-5);
    font-size: 28px;
    font-weight: var(--sw-weight-bold);
    letter-spacing: -0.01em;
    color: var(--sw-text);
  }

  .root .search input {
    height: var(--sw-hit-touch);
    font-size: var(--sw-size-body);
  }

  .root .search .ic {
    top: 14px;
  }

  .root h2 {
    margin: 18px 6px 6px;
  }

  .root .list.untitled {
    margin-top: 28px;
  }

  .root .list {
    gap: 0;
    background: var(--sw-chrome);
    border: 1px solid var(--sw-hairline);
    border-radius: 10px;
    overflow: hidden;
  }

  .root .list a {
    min-height: 46px;
    border-radius: 0;
    padding: 0 14px;
    color: var(--sw-text);
    font-size: var(--sw-size-body);
  }

  .root .list a + a {
    border-top: 1px solid var(--sw-hairline);
  }

  .root .list .ic {
    width: 20px;
    height: 20px;
    color: var(--sw-text-2);
  }

  .root .chevron {
    display: block;
    margin-left: var(--sw-2);
  }

  @media (pointer: coarse) {
    .root .list a {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
