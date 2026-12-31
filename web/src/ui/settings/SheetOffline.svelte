<!--
  The line an open sheet shows while the server isn't answering: the page's
  banner is behind the sheet, so the sheet says it too. Its server writes are disabled meanwhile; Cancel still works.
-->
<script lang="ts">
  import { NOT_ANSWERING, NOT_ANSWERING_DETAIL } from './lines';
</script>

<p class="offline" role="status" data-sheet-offline><b>{NOT_ANSWERING}</b> {NOT_ANSWERING_DETAIL}</p>

<style>
  .offline {
    margin: 0 0 var(--sw-4);
    padding: 8px 12px;
    border-radius: 8px;
    background: rgba(214, 69, 69, 0.1);
    box-shadow: inset 0 0 0 1px rgba(214, 69, 69, 0.35);
    font-size: var(--sw-size-small);
    line-height: 1.45;
  }

  b {
    font-weight: var(--sw-weight-semibold);
  }
</style>
