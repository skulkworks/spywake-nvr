<!--
  Editing camera text, over the page: one text (`row`), or how every text looks (none). The picture is first and stays in
  view, with the change on it as it is made; nothing is sent before Save.
-->
<script lang="ts">
  import { tick, untrack } from 'svelte';
  import type { TextOverlay, TextOverlayStyle } from '../../lib/sw/api';
  import type { TextConfig } from '../../lib/sw/text-overlay-format';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { distanceProblem, PIECES, placeLabel, textProblem, unknownPiece, withPiece } from './camera-text';
  import PlacePicker from './PlacePicker.svelte';
  import Segmented from './Segmented.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import SheetOffline from './SheetOffline.svelte';
  import type { TextPicture } from './TextOverlayPreview.svelte';
  import TextPictureView from './TextPictureView.svelte';
  import TextStyleFields from './TextStyleFields.svelte';

  type Opened = { readonly rows: readonly TextOverlay[]; readonly style: TextOverlayStyle };
  let { title, picture, config, row: first, index = 0, onsave, onremove, onclose }: {
    title: string;
    picture: TextPicture | undefined;
    config: TextConfig;
    /** The text to edit, at `index` of the camera's; a new one goes after the last. */
    row?: TextOverlay;
    index?: number;
    /** Saves it over what the sheet was opened on, and says why it couldn't. */
    onsave: (opened: Opened, change: { readonly rows: TextOverlay[] } | { readonly style: TextOverlayStyle }) => Promise<string | null>;
    /** For a text that is there already. */
    onremove?: (opened: Opened) => Promise<string | null>;
    onclose: () => void;
  } = $props();

  const { connection } = useSession();
  const uid = Math.random().toString(36).slice(2);
  /** The others as they were: the page's own may change, or go, while this is up. */
  const opened: Opened = untrack(() => ({ rows: [...config.rows], style: config.style }));
  let row = $state(untrack(() => first && ({ ...first })));
  let style = $state(untrack(() => ({ ...config.style })));
  let own = $state(untrack(() => Object.values(first?.style ?? {}).some((value) => value != null)));
  let saving = $state(false);
  let message = $state('');
  let previewHeight = $state(0);
  let field: HTMLInputElement | undefined = $state();

  const known = (given: TextOverlay['style']) => Object.fromEntries(Object.entries(given ?? {}).filter(([, value]) => value != null));
  const rows = $derived.by(() => {
    const next = [...opened.rows];
    if (row) next[index] = { ...row, style: own ? row.style : undefined };
    return next;
  });
  /** The text being edited shows even while it is switched off, or its distance is being typed. */
  const text = $derived({ ...config, style, rows: rows.map((each, i) => (!row || i !== index ? each
    : { ...each, enabled: true, margin_pct: distanceProblem(each) ? first!.margin_pct : each.margin_pct })) });
  const problem = $derived(row ? textProblem(row) : null);
  const tooFar = $derived(row ? distanceProblem(row) : null);
  const unknown = $derived(row ? unknownPiece(row.template) : null);

  async function press(word: string) {
    if (!row) return;
    const end = row.template.length;
    const next = withPiece(row.template, word, field?.selectionStart ?? end, field?.selectionEnd ?? end);
    row.template = next.text;
    await tick();
    field?.focus();
    field?.setSelectionRange(next.caret, next.caret);
  }

  async function send(run: () => Promise<string | null>) {
    if (saving) return;
    saving = true;
    message = '';
    const refused = await run();
    saving = false;
    if (refused) message = refused;
    else onclose();
  }
  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (problem || tooFar || $connection.down) return;
    void send(() => onsave(opened, row ? { rows: $state.snapshot(rows) as TextOverlay[] } : { style: $state.snapshot(style) }));
  }
</script>

{#snippet distance()}
  <span class="hint distance" class:bad={tooFar !== null} id="{uid}-distance">{tooFar ?? 'Of the picture’s height, from 0 to 12.'}</span>
{/snippet}

<SettingsDialog {title} name="camera-text" wide {onclose}>
  <form onsubmit={submit} style:--preview="{previewHeight}px">
    {#if $connection.down}<SheetOffline />{/if}
    <div class="preview" bind:clientHeight={previewHeight}><TextPictureView {picture} {text} /></div>
    {#if row}
      <label class="name" for="{uid}-text">Text</label>
      <input class="nf-field" id="{uid}-text" bind:this={field} bind:value={row.template} autocomplete="off" spellcheck="false" aria-describedby="{uid}-help" data-autofocus />
      <div class="pieces" role="group" aria-label="Add to the text">
        {#each PIECES as piece (piece.word)}
          <button type="button" class="nf-chip" onclick={() => press(piece.word)}>{piece.label}</button>
        {/each}
      </div>
      <p class="hint" class:bad={problem !== null} id="{uid}-help">
        {problem ?? (unknown ? `${unknown} stands for nothing, so it is shown as you typed it.` : 'What is in braces is filled in on each picture.')}
      </p>
    {/if}
    <div class="group">
      {#if row}
        <SettingsRow title="Position" help={placeLabel(row.anchor)} stack>
          {#snippet control()}
            <span class="visually-hidden" id="{uid}-place">Position</span>
            <PlacePicker value={row!.anchor} labelledby="{uid}-place" onchange={(anchor) => { row!.anchor = anchor; }} />
          {/snippet}
        </SettingsRow>
        <SettingsRow title="Distance from the edge" detail={distance}>
          {#snippet control()}
            <label class="amount">
              <input class="nf-field" type="number" inputmode="numeric" min="0" max="12" aria-label="Distance from the edge, in percent" aria-describedby="{uid}-distance" aria-invalid={tooFar !== null} value={row!.margin_pct}
                oninput={(event) => { row!.margin_pct = event.currentTarget.valueAsNumber; }} />
              %
            </label>
          {/snippet}
        </SettingsRow>
        <SettingsRow title="Font Style" stack>
          {#snippet control()}
            <span class="visually-hidden" id="{uid}-look">Font Style</span>
            <Segmented name="{uid}-look" labelledby="{uid}-look" options={[{ value: 'same', label: 'Same as the others' }, { value: 'own', label: 'Its own' }]}
              value={own ? 'own' : 'same'} onchange={(value) => { own = value === 'own'; }} />
          {/snippet}
        </SettingsRow>
        {#if own}
          <TextStyleFields style={{ ...style, ...known(row.style) }} changed={(change) => { row!.style = { ...known(row!.style), ...change }; }} />
        {/if}
      {:else}
        <TextStyleFields {style} changed={(change) => { style = { ...style, ...change }; }} />
      {/if}
    </div>
    <p class="message" role="status">{message}</p>
    <div class="buttons" data-sheet-buttons>
      {#if onremove}<button type="button" class="nf-btn nf-quiet remove" disabled={saving || $connection.down} onclick={() => send(() => onremove(opened))}>Remove</button>{/if}
      <button type="button" class="nf-btn" onclick={onclose}>Cancel</button>
      <button type="submit" class="nf-btn nf-main" disabled={saving || problem !== null || tooFar !== null || $connection.down}>Save</button>
    </div>
  </form>
</SettingsDialog>

<style>
  /* It stays while the fields under it scroll, as wide as the sheet so that they go behind it. */
  .preview {
    position: sticky;
    top: calc(-1 * var(--sw-6));
    z-index: 1;
    margin: 0 calc(-1 * var(--sw-6)) var(--sw-5);
    padding: 0 var(--sw-6);
    background: var(--sw-chrome);
  }

  /* Never so tall that the fields have no room, whichever way a phone is held. */
  .preview :global(.picture) {
    width: min(100%, 60dvh);
    margin-inline: auto;
    overflow: hidden;
    border-radius: var(--sw-r-card);
  }

  /* A field with the keyboard's focus scrolls to below it. */
  form :global(:is(input, button)) {
    scroll-margin-top: calc(var(--preview) + var(--sw-4));
  }

  @media (max-height: 500px) {
    .preview { position: static; }
    form :global(:is(input, button)) { scroll-margin-top: var(--sw-4); }
  }

  .name {
    display: block;
    margin-bottom: var(--sw-3);
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .pieces {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-4);
    margin-top: var(--sw-5);
  }

  .hint,
  .message {
    margin: var(--sw-4) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .hint.distance {
    display: block;
    margin-top: var(--sw-1);
  }

  .hint.bad,
  .message {
    color: var(--sw-bad-text);
  }

  .message:empty {
    display: none;
  }

  .group {
    margin-top: var(--sw-6);
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-card);
  }

  .amount {
    display: inline-flex;
    align-items: center;
    gap: var(--sw-3);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .amount .nf-field {
    width: 72px;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
    margin-top: var(--sw-6);
  }

  @media (min-width: 700px) {
    .remove {
      margin-right: auto;
    }
  }
</style>
