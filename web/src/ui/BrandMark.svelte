<!--
  The Spywake ship beside the name: the colour drawing from brand/ (never changed here), as a fingerprinted file
  under /assets/. At the top bar's 20 px the ship fills the box and stays sharp at any scale; the 32 and 64 px rasters
  put it inside the icon's navy tile, which merges with the dark bar and leaves a ship of about 14 px.
-->
<script lang="ts">
  import shipUrl from '../../../brand/Spywake-Color.svg?no-inline';

  let { size }: { size: number } = $props();
</script>

<img class="mark" src={shipUrl} width={size} height={size} alt="" aria-hidden="true" data-brand-mark draggable="false" />

<style>
  .mark {
    display: block;
    flex: none;
    user-select: none;
  }
</style>
