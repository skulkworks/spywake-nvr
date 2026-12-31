<!--
  An event opened from a day tried (`TryDay`), over the sheet it came from, which keeps what isn't saved: its video in
  the camera's own view, from the event's first picture and with its boxes, as the Events page plays it. Without video
  kept, or with its camera disabled, its picture and why there is no more. One that only a look at the video found
  isn't stored: it plays the same, without boxes.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
    import { rowTarget } from '../camera-event-route';
  import CameraScreen from '../CameraScreen.svelte';
  import { classNamesMap, classParents } from '../events';
  import { eventHeadline } from '../events/list-model';
  import EventSnapshot from '../EventSnapshot.svelte';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { formatTime } from '../timeline/timezone';
  import type { Opened } from './try-day';

  let { opened, onclose }: { opened: Opened; onclose: () => void } = $props();
  const item = $derived(opened.item);

  const session = useSession();
  const { recorder, catalog, zones } = session;
  const camera = $derived($catalog?.find((each) => each.id === item.camera_id) ?? null);
  const disabled = $derived(camera?.state === 'disabled');
  const title = $derived(eventHeadline(item, classNamesMap($recorder?.info.classes), classParents($recorder?.info.classes), $zones));
  const when = $derived(formatTime(item.activity_start_us, $recorder?.info.timezone ?? 'UTC'));

  /** Whether video of it is kept, main or sub; null while that is being asked, and when the server doesn't say. */
  let kept = $state<boolean | null>(null);
  let asked = $state(false);
  const asking = new AbortController();
  onDestroy(() => asking.abort());
  void (async () => {
    const event = item;
    const range = { start_us: event.activity_start_us, end_us: Math.max(event.activity_end_us, event.activity_start_us + 1) };
    const found = await Promise.all((['main', 'sub'] as const).map((stream) =>
      session.client.coverage(event.camera_id, { ...range, stream }, { limit: 1 }, asking.signal)));
    if (asking.signal.aborted) return;
    kept = found.some((each) => each.ok && each.value.items.length > 0) ? true : found.every((each) => each.ok) ? false : null;
    asked = true;
  })();
  const embed = $derived({ event: rowTarget(item, null), pick: 1, item, tracks: item.track_ids });
</script>

<SettingsDialog {title} name="try-event" wide {onclose}>
  <div class="event" data-try-event={disabled ? 'disabled' : !asked ? 'asking' : kept === false ? 'no-video' : 'video'}>
    <p class="meta">{camera?.name ?? 'A removed camera'} · {when}</p>
    {#if !camera || disabled || (asked && kept === false)}
      {#if opened.picture}<img src={opened.picture} alt="" />{:else}<EventSnapshot {item} lookup="found" showHeader={false} />{/if}
      <p class="meta">{!camera ? 'No video.' : disabled ? `No video: ${camera.name} is disabled.` : 'No video was kept of this event.'}</p>
    {:else if asked}
      <div class="player"><CameraScreen id={item.camera_id} plainMotion="faint" {embed} /></div>
      {#if opened.picture}<p class="meta">Found by checking the video. The cameras didn’t notice it then, so it has no boxes.</p>{/if}
    {/if}
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="nf-btn nf-main" data-autofocus onclick={onclose} data-try-event-close>Done</button>
    </div>
  </div>
</SettingsDialog>

<style>
  .event {
    display: flex;
    flex-direction: column;
    gap: var(--sw-4);
    min-width: 0;
  }

  .meta {
    margin: 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  img {
    width: 100%;
    border-radius: var(--sw-r-tile);
  }

  .player {
    display: flex;
    height: min(62dvh, 560px);
    min-height: 0;
    border-radius: var(--sw-r-tile);
    overflow: hidden;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
  }
</style>
