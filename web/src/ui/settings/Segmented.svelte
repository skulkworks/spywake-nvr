<!--
  A segmented control for one choice of a few (Events, At, a receiver's kind): native radios in a row, so a keyboard
  moves through them with the arrow keys and a screen reader hears a radio group named by `labelledby`.
  Each segment is the radio's label; the radio itself covers it, invisible, so a click or tap lands on it.
  The group is one Tab stop: the checked radio (or the first) is tabbable, the others take tabindex -1, and the arrow
  keys move within it.
-->
<script lang="ts" generics="V extends string">
  let { name, labelledby, options, value, onchange, ...rest }: {
    /** The radios' group name, unique on the page. */
    name: string;
    /** The ID of the element that names the group. */
    labelledby: string;
    /** `off`: why it can't be chosen now. */
    options: readonly { readonly value: V; readonly label: string; readonly off?: string | null }[];
    value: V | null;
    onchange: (value: V) => void;
    /** Data attributes for tests, such as `data-rule-events`. */
    [key: `data-${string}`]: unknown;
  } = $props();
</script>

<div class="nf-seg" role="radiogroup" aria-labelledby={labelledby} {...rest}>
  {#each options as option, index (option.value)}
    {@const stop = value === option.value || (index === 0 && !options.some((each) => each.value === value))}
    <label class="nf-seg-option" title={option.off ?? undefined}>
      <input type="radio" {name} value={option.value} tabindex={stop ? 0 : -1} checked={value === option.value} disabled={Boolean(option.off)} onchange={() => onchange(option.value)} />
      <span>{option.label}</span>
    </label>
  {/each}
</div>
