<!--
  A time of day to type, written in the server's time format (`time-format.ts`). The browser's own time field can't be
  used: it always follows the browser's 12 or 24-hour setting. Either way of writing a time is taken, whichever is set,
  on leaving the field or with Enter. What is being typed is in `typed` until then, whatever else changes, for the parent
  to know of it (`typedOther`); what isn't a time stays there, for the parent to say so and keep it from being saved
  (`notATime`).
-->
<script lang="ts" module>
  import { parseMinute as parse } from '../time-format';

  /** What was typed and not taken yet; `left` once the field was left, or Enter pressed, with something that isn't a time. */
  export type Typed = { readonly text: string; readonly left: boolean };

  /** What to say about what a time field holds, or null while it is a time or still being typed. */
  export function notATime(typed: Typed | null): string | null {
    if (!typed?.left || parse(typed.text) !== null) return null;
    const text = typed.text.trim();
    return `${text ? `“${text}” isn’t a time.` : 'A time is missing.'} Type one like 22:30 or 10:30\u00a0PM.`;
  }
  /** Whether what was typed is something else than `minute`: a change not taken yet. */
  export const typedOther = (typed: Typed | null, minute: number): boolean => typed !== null && parse(typed.text) !== minute;
</script>

<script lang="ts">
  import { minuteText, parseMinute } from '../time-format';

  let { minute, label, typed = $bindable(null), onchange, ...rest }: {
    /** Minutes after midnight. */
    minute: number;
    label: string;
    /** What was typed and not taken; null while the field shows `minute`. */
    typed?: Typed | null;
    onchange: (minute: number) => void;
    /** Data attributes for tests, such as `data-time`. */
    [key: `data-${string}`]: unknown;
  } = $props();

  const text = $derived(minuteText(minute));

  function take(input: HTMLInputElement) {
    const next = parseMinute(input.value);
    if (next === null) {
      typed = { text: input.value, left: true };
      return;
    }
    typed = null;
    if (next !== minute) onchange(next);
    // The time as it is written here, also when what was typed changes nothing.
    input.value = minuteText(next);
  }
</script>

<input class="nf-field" type="text" autocomplete="off" spellcheck="false" aria-label={label} value={typed?.text ?? text}
  aria-invalid={notATime(typed) !== null} oninput={(event) => { typed = { text: event.currentTarget.value, left: typed?.left ?? false }; }}
  onblur={(event) => take(event.currentTarget)}
  onkeydown={(event) => { if (event.key === 'Enter' && !event.isComposing) take(event.currentTarget); }} {...rest} />

<style>

  input:global(.nf-field)[aria-invalid='true'] {
    border-color: var(--sw-bad);
  }
</style>
