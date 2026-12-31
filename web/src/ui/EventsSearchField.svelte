<!--
  The search field over the Events list: words, searched on Return or half a second after the
  last letter, or an event to find similar ones to, with its picture. The cross and Esc clear it. The apps' is
  `EventSearchField` in `EventSearchViews.swift`, in the same place with the same words.
-->
<script lang="ts">
  import type { IncidentItem } from '../lib/sw/api';
  import { searchFieldKey, TYPING_PAUSE_MS, wordsAsked } from './events/search';
  import { thumbChoice, type ThumbnailCache } from './events/thumbs';
  import { ICONS } from './grid-icons';

  interface Props {
    /** The words being searched for now, or null. */
    words: string | null;
    /** The event results are like, in words ("Like Person, 07:47"), and the event once it is known; null for words. */
    like: { readonly text: string; readonly item: IncidentItem | null } | null;
    thumbs: ThumbnailCache | null;
    /** Null ends the search. */
    onsearch: (words: string | null) => void;
    /** Return: on to the results. */
    ondone: () => void;
    /** ↑ and ↓ typed here go through the results. */
    onstep: (direction: 'older' | 'newer') => void;
  }
  let { words, like, thumbs, onsearch, ondone, onstep }: Props = $props();

  let input: HTMLInputElement | undefined = $state();
  let typed = $state('');
  let pause: ReturnType<typeof setTimeout> | null = null;
  const settle = () => {
    if (pause !== null) clearTimeout(pause);
    pause = null;
  };
  $effect(() => settle);
  // The search changed somewhere else (Clear, Back, Find similar): the field says what it is now. Letters typed since
  // the last search stay.
  let asked: string | null = null;
  $effect(() => {
    if (words === asked) return;
    asked = words;
    settle();
    typed = words ?? '';
  });
  function search(next: string | null) {
    settle();
    if (next === asked && (next !== null || !like)) return;
    asked = next;
    onsearch(next);
  }
  function onType() {
    settle();
    const next = wordsAsked(typed);
    // Taking the last letter away ends the search; an event to be like stays until there are words.
    if (next === null) {
      if (!like) search(null);
    } else pause = setTimeout(() => search(next), TYPING_PAUSE_MS);
  }
  function clear() {
    typed = '';
    search(null);
  }
  /** `/` and ⌘F. */
  export function focus() {
    input?.focus();
    input?.select();
  }
  function onKey(event: KeyboardEvent) {
    const does = searchFieldKey(event, typed, like !== null);
    if (does === null) return;
    event.preventDefault();
    if (does === 'search') {
      const next = wordsAsked(typed);
      if (next !== null) search(next);
      if (next !== null || like) ondone();
      return;
    }
    if (event.key === 'Escape') event.stopPropagation();
    if (does === 'clear') clear();
    else if (does === 'leave') ondone();
    else onstep(does);
  }

  let canvas: HTMLCanvasElement | undefined = $state();
  let pictured = $state(false);
  $effect(() => {
    const element = canvas, item = like?.item, snapshot = item?.snapshot;
    pictured = false;
    if (!element || !item || !snapshot || !thumbs) return;
    const ratio = devicePixelRatio || 1, drawn = element.clientWidth;
    let gone = false;
    const show = async (whole: boolean) => {
      const { width, crop } = thumbChoice(snapshot, drawn, ratio, whole);
      const picture = thumbs.peek(snapshot.id, width, crop) ?? await thumbs.get(snapshot.id, width, crop, item.camera_id);
      if (gone) return;
      if (!picture) {
        if (crop) void show(true);
        return;
      }
      element.width = Math.round(drawn * ratio);
      element.height = Math.round(element.clientHeight * ratio);
      const fit = Math.max(element.width / picture.width, element.height / picture.height);
      const w = element.width / fit, h = element.height / fit;
      element.getContext('2d')?.drawImage(picture as unknown as CanvasImageSource, (picture.width - w) / 2, (picture.height - h) / 2, w, h, 0, 0, element.width, element.height);
      pictured = true;
    };
    void show(false);
    return () => { gone = true; };
  });
</script>

<div class="search" role="search" data-events-search={like ? 'like' : words !== null ? 'words' : 'none'}>
  <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.search} /></svg>
  {#if like}
    <span class="like" title={like.text} data-search-like>
      <canvas class:pictured bind:this={canvas} aria-hidden="true"></canvas><span class="says">{like.text}</span>
    </span>
  {/if}
  <input
    bind:this={input}
    bind:value={typed}
    class="si-input"
    class:after={like}
    type="text"
    inputmode="search"
    enterkeyhint="search"
    maxlength="200"
    placeholder={like ? '' : 'Search events, such as red van'}
    aria-label="Search events"
    autocomplete="off"
    autocapitalize="off"
    spellcheck="false"
    data-search-words
    oninput={onType}
    onkeydown={onKey}
  />
  {#if typed || like}
    <button type="button" class="x" aria-label="Clear the search" title="Clear the search (Esc)" data-search-clear onclick={() => { clear(); input?.focus(); }}>
      <svg class="ic sm" viewBox="0 0 20 20" aria-hidden="true"><path d="M5.5 5.5l9 9M14.5 5.5l-9 9" /></svg>
    </button>
  {:else}
    <kbd aria-hidden="true">/</kbd>
  {/if}
</div>

<style>
  .search { display: flex; align-items: center; gap: var(--sw-4); min-width: 0; height: 34px; padding: 0 var(--sw-2) 0 10px; border-radius: var(--sw-r-control); background: var(--sw-raised); box-shadow: inset 0 0 0 1px var(--sw-hairline); color: var(--sw-text-2); }
  .search:is(:hover, :focus-within) { background: var(--sw-control); box-shadow: inset 0 0 0 1px var(--sw-hairline-strong); }
  .ic { width: 18px; height: 18px; flex: none; stroke: currentColor; fill: none; stroke-width: 1.6; stroke-linecap: round; stroke-linejoin: round; }
  .ic.sm { width: 15px; height: 15px; }
  input { flex: 1 1 60px; min-width: 0; height: 100%; padding: 0; border: 0; background: transparent; box-shadow: none; color: var(--sw-text); font: inherit; font-size: var(--sw-size-small); text-overflow: ellipsis; }
  input::placeholder { color: var(--sw-text-3); opacity: 1; }
  input.after { flex: 1 1 12px; }
  .x { flex: none; display: grid; place-items: center; width: 28px; height: 28px; padding: 0; border: 0; border-radius: var(--sw-r-tile); background: transparent; color: var(--sw-text-2); cursor: pointer; touch-action: manipulation; }
  kbd { flex: none; margin-right: var(--sw-3); padding: 0 var(--sw-3); border-radius: 4px; background: var(--sw-control); color: var(--sw-text-2); font-family: inherit; font-size: 11px; line-height: 17px; }
  .search:focus-within kbd { visibility: hidden; }
  .like { flex: 0 1 auto; display: flex; align-items: center; gap: 7px; min-width: 0; padding: 3px 9px 3px 3px; border-radius: var(--sw-r-tile); background: var(--sw-accent-tint); color: var(--sw-text); font-size: var(--sw-size-caption); font-weight: var(--sw-weight-medium); }
  .says { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  canvas { flex: none; width: 36px; height: 20px; border-radius: 4px; background: var(--sw-control); }
  canvas:not(.pictured) { opacity: 0.6; }

  /* 16 px under a finger: Safari on a phone zooms the page into a smaller field. */
  @media (pointer: coarse) {
    .search { height: var(--sw-hit-touch); }
    input { font-size: 16px; }
    .x { width: 40px; height: 40px; }
    kbd { display: none; }
    .like { font-size: var(--sw-size-small); }
    canvas { width: 46px; height: 26px; }
  }
</style>
