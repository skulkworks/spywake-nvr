<!--
  A row's review: a change of two fields (Stills) met a change made on
  another device, so nothing more was sent. The sheet shows the row's value as the server has it now and the person's,
  from the item the review kept; Use Yours makes the change again on top of what is there now, and Cancel keeps it.
-->
<script lang="ts">
  import { capital } from '../words';
  import ConfirmSheet from './ConfirmSheet.svelte';

  let { row, title, now, yours, onuse, onkeep }: {
    row: string;
    /** The row's title ("Stills"). */
    title: string;
    /** The row's value now and the person's, in words. */
    now: string;
    yours: string;
    onuse: () => void;
    onkeep: () => void;
  } = $props();
</script>

<ConfirmSheet title="Changed on another device" confirm="Use Yours" name="analysis-review" onconfirm={onuse} oncancel={onkeep}>
  <p>{title} was changed on another device while you were editing.</p>
  <ul class="values" data-review-row={row}>
    <li>Now: {capital(now)}</li>
    <li>Yours: {capital(yours)}</li>
  </ul>
  <p>Use Yours makes your change on top of what the server has now. Cancel keeps it as it is.</p>
</ConfirmSheet>

<style>
  .values {
    margin: 0 0 10px;
    padding-left: 18px;
  }
</style>
