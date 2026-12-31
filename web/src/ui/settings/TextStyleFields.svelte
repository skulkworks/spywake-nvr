<!-- Font Style: the letters of camera text, their size, colour, edge and what is behind it. A row each, for the text sheets. -->
<script lang="ts">
  import type { TextOverlayStyle } from '../../lib/sw/api';
  import Segmented from './Segmented.svelte';
  import SettingsRow from './SettingsRow.svelte';

  let { style, changed }: {
    style: TextOverlayStyle;
    /** The one thing changed. */
    changed: (value: Partial<TextOverlayStyle>) => void;
  } = $props();
  const uid = Math.random().toString(36).slice(2);
  const choices = {
    font: { title: 'Letters', options: [{ value: 'system', label: 'Standard' }, { value: 'rounded', label: 'Rounded' }] },
    weight: { title: 'Weight', options: [{ value: 'regular', label: 'Regular' }, { value: 'bold', label: 'Bold' }] },
    edge: { title: 'Edge', options: [{ value: 'shadow', label: 'Shadow' }, { value: 'outline', label: 'Outline' }, { value: 'none', label: 'None' }] },
    background: { title: 'Behind it', options: [{ value: 'none', label: 'Nothing' }, { value: 'box', label: 'Dark box' }] },
  } as const;
</script>

{#snippet choice(key: keyof typeof choices)}
  <SettingsRow title={choices[key].title} stack>
    {#snippet control()}
      <span class="visually-hidden" id="{uid}-{key}">{choices[key].title}</span>
      <Segmented name="{uid}-{key}" labelledby="{uid}-{key}" options={choices[key].options} value={style[key]} onchange={(value) => changed({ [key]: value })} />
    {/snippet}
  </SettingsRow>
{/snippet}
{#snippet percent(key: 'size_pct' | 'opacity_pct', title: string, help: string | undefined, min: number, max: number)}
  <SettingsRow {title} {help}>
    {#snippet control()}
      <label class="amount">
        <input class="nf-field" type="number" inputmode="numeric" aria-label="{title}, in percent" {min} {max} value={style[key]}
          oninput={(event) => { const n = event.currentTarget.valueAsNumber; if (Number.isInteger(n) && n >= min && n <= max) changed({ [key]: n }); }}
          onchange={(event) => { event.currentTarget.value = String(style[key]); }} />
        %
      </label>
    {/snippet}
  </SettingsRow>
{/snippet}

{@render choice('font')}
{@render choice('weight')}
{@render percent('size_pct', 'Size', 'Of the picture’s height, from 1 to 8. Never too small to read, so a small picture like this one may not change.', 1, 8)}
<SettingsRow title="Colour">
  {#snippet control()}
    <input class="colour" type="color" aria-label="Colour" value={style.color.toLowerCase()} oninput={(event) => changed({ color: event.currentTarget.value.toUpperCase() })} />
  {/snippet}
</SettingsRow>
{@render choice('edge')}
{@render choice('background')}
{@render percent('opacity_pct', 'Opacity', undefined, 0, 100)}

<style>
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

  .colour {
    width: 72px;
    height: 34px;
    padding: 3px;
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    cursor: pointer;
  }

  .colour::-webkit-color-swatch-wrapper {
    padding: 0;
  }

  .colour::-webkit-color-swatch {
    border: 0;
    border-radius: 5px;
  }

  .colour:is(:hover, :focus-visible) {
    border-color: var(--sw-field-line-hover);
    background: var(--sw-control-hover);
  }

  @media (max-width: 699px), (pointer: coarse) {
    .colour {
      height: var(--sw-hit-touch);
    }
  }
</style>
