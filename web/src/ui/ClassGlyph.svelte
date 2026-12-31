<!--
  An event's class symbol (person, vehicle, animal, motion, unknown) in its class colour: what an event row shows until
  its snapshot is drawn, and what the disabled page and the events player show for an event with no picture kept.
-->
<script lang="ts">
  import type { EventClass } from './timeline/events';

  let { cls, size = 22 }: { cls: EventClass; size?: number } = $props();
</script>

<svg class="glyph cls-{cls}" viewBox="0 0 20 20" width={size} height={size} aria-hidden="true" focusable="false" data-class-glyph={cls}>
  {#if cls === 'person'}
    <circle cx="10" cy="5.5" r="2.5" /><path d="M5.5 17v-3.5a4.5 4.5 0 0 1 9 0V17" />
  {:else if cls === 'vehicle'}
    <path d="M3 13.5V11l2-4h10l2 4v2.5z" /><circle cx="6.5" cy="14" r="1.5" /><circle cx="13.5" cy="14" r="1.5" />
  {:else if cls === 'animal'}
    <circle cx="6" cy="7" r="1.6" /><circle cx="10" cy="5.2" r="1.6" /><circle cx="14" cy="7" r="1.6" /><path d="M6.5 14.5c0-2.5 1.6-4.5 3.5-4.5s3.5 2 3.5 4.5c0 1.6-1.6 1.8-3.5 1.8s-3.5-.2-3.5-1.8z" />
  {:else if cls === 'camera'}
    <rect x="2.5" y="5.5" width="11" height="9" rx="2" /><path d="M13.5 9l4-2.5v7l-4-2.5" />
  {:else if cls === 'left_object'}
    <rect x="4" y="6" width="12" height="10" rx="1.5" /><path d="M4 9.5h12M10 6v3.5" />
  {:else if cls === 'motion'}
    <path d="M3 10h2.5l2-4.5 3 9 2-4.5H17" />
  {:else}
    <circle cx="10" cy="10" r="6" /><path d="M8.4 8.2a1.7 1.7 0 0 1 3.2.8c0 1.2-1.6 1.5-1.6 2.5" /><circle cx="10" cy="14" r="0.5" />
  {/if}
</svg>

<style>
  .glyph {
    flex: none;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .cls-person { color: var(--sw-person); }
  .cls-vehicle { color: var(--sw-vehicle); }
  .cls-animal { color: var(--sw-animal); }
  .cls-camera { color: var(--sw-camera); }
  .cls-left_object { color: var(--sw-left-object); }
  .cls-motion { color: var(--sw-motion); }
  .cls-unknown { color: var(--sw-unknown); }
</style>
