<!--
  The line under a Settings row after a write: amber for a change made elsewhere,
  red for a refusal or an outcome the client couldn't confirm, with the line's action ("Change to 14 Days",
  "Try Again") when it has one. Its words come from `lines.ts`.
-->
<script lang="ts">
  import type { RowLine } from './lines';

  let { line, onaction }: { line: RowLine; onaction?: (kind: NonNullable<RowLine['action']>['kind']) => void } = $props();
</script>

<p class="line {line.tone}" role="status" data-row-line={line.tone}>
  <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M10 3.5 17.5 16.5h-15z" /><path d="M10 8.5v3.5M10 14.3v.2" /></svg>
  <span>
    {line.text}
    {#if line.action && onaction}
      {@const action = line.action}
      <button type="button" class="link sw-link" data-row-line-action={action.kind} onclick={() => onaction(action.kind)}>{action.label}</button>
    {/if}
  </span>
</p>

<style>
  .line {
    display: flex;
    align-items: flex-start;
    gap: var(--sw-3);
    margin: var(--sw-3) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
  }

  .line.bad {
    color: #ef7b7b;
  }

  .line.slow {
    color: var(--sw-slow);
  }

  .line.info {
    color: var(--sw-text-2);
  }

  .ic {
    width: 14px;
    height: 14px;
    flex: none;
    margin-top: 1px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .link {
    margin-left: var(--sw-2);
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  /* The line's button is a tap target too. */
  @media (pointer: coarse) {
    .link {
      display: inline-flex;
      align-items: center;
      min-height: var(--sw-hit-touch);
      vertical-align: middle;
    }
  }
</style>
