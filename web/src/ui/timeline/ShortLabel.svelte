<!--
  A day ("Wed 30 Dec") or a span ("12 h 30 min") on a button, in one piece that names what a narrow row may leave out:
  `[data-drop='weekday']` and `[data-drop='minutes']`, the word after the minutes of a span with hours. The row hides
  them by its own width.
-->
<script lang="ts">
  let { text }: { text: string } = $props();
  const parts = $derived.by(() => {
    const [, hours = '', minutes = '', weekday = '', rest = text] = /^(?:(.* h \d+)( min)|(\p{L}+ (?=\d))?(.*))$/u.exec(text) ?? [];
    return minutes ? { weekday: '', text: hours, minutes } : { weekday, text: rest, minutes: '' };
  });
</script>

<span>{#if parts.weekday}<span data-drop="weekday">{parts.weekday}</span>{/if}{parts.text}{#if parts.minutes}<span data-drop="minutes">{parts.minutes}</span>{/if}</span>
