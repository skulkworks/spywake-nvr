<!-- A camera's picture now with its text on it, large, for the camera text settings; a plain one while there is none. -->
<script lang="ts" module>
  import type { TextFrame as Frame } from '../../lib/sw/text-overlay-format';
  export type TextPicture = { readonly bitmap: ImageBitmap; readonly frame: Frame };
</script>

<script lang="ts">
  import type { TextConfig } from '../../lib/sw/text-overlay-format';
  import { untrack } from 'svelte';
  import { frameStream, frameWanted } from './camera-frame';
  import { pageVisible } from '../page-visible';
  import { useSession } from '../session-context';
  import TextPictureView from './TextPictureView.svelte';

  let { id, disabled, text, active = false, picture = $bindable() }: { id: string; disabled: boolean; text: TextConfig;
    /** A sheet over the page shows it too, wherever the page is scrolled. */
    active?: boolean;
    /** The camera's picture now and what it says of itself, for a sheet that shows the same one. */
    picture?: TextPicture } = $props();
  const { access, grants, health } = useSession();
  const live = $derived.by(() => {
    const current = $health.get(id);
    return frameWanted(disabled, current ? frameStream(current).state : null);
  });
  let host: HTMLElement;
  let inView = $state(false);
  $effect(() => {
    const observer = new IntersectionObserver(([entry]) => { inView = entry.isIntersecting; });
    observer.observe(host);
    return () => observer.disconnect();
  });
  let failed = $state(false);
  const allowed = $derived(!disabled && $access === 'current' && $grants.ready);
  const looked = $derived(pageVisible() && (inView || active));
  let image: ImageBitmap | undefined;
  // Kept while it is scrolled out of view, and gone with the right to see it.
  $effect(() => {
    if (allowed) return () => { image?.close(); image = picture = undefined; failed = false; };
  });
  $effect(() => {
    if (!allowed || !looked) return;
    const abort = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    const load = async () => {
      // Not while the camera sends nothing, or before its state is here: that is looked at again soon.
      const wanted = untrack(() => live);
      const signal = AbortSignal.any([abort.signal, AbortSignal.timeout(8_000)]);
      try {
        if (!wanted) throw new Error();
        const answer = await fetch(`/v0/cameras/${encodeURIComponent(id)}/frame?look=${Date.now()}`, { signal });
        if (!answer.ok) throw new Error();
        const bitmap = await createImageBitmap(await answer.blob());
        if (signal.aborted) { bitmap.close(); throw new Error(); }
        image?.close();
        image = bitmap;
        const number = (key: string) => Number(answer.headers.get(key)) || undefined;
        const stream = answer.headers.get('x-frame-stream');
        const pts = answer.headers.get('x-frame-us');
        picture = { bitmap, frame: { pts: pts === null ? undefined : Number(pts), stream: stream === 'main' || stream === 'sub' ? stream : undefined,
          width: number('x-frame-source-width'), height: number('x-frame-source-height') } };
        failed = false;
      } catch {
        if (!abort.signal.aborted) failed = untrack(() => $health.has(id));
      } finally {
        if (!abort.signal.aborted) timer = setTimeout(load, wanted ? 10_000 : 1_000);
      }
    };
    void load();
    return () => { abort.abort(); clearTimeout(timer); };
  });
</script>

<div bind:this={host} class="host">
  <TextPictureView {picture} {text} />
  {#if !picture && (failed || disabled)}
    <p>{disabled ? 'No picture while the camera is disabled' : 'No recent picture'}</p>
  {:else if picture && failed}
    <p>Last picture</p>
  {/if}
</div>

<style>
  .host { position: relative; }
  p {
    position: absolute;
    bottom: var(--sw-4);
    left: 50%;
    translate: -50% 0;
    margin: 0;
    padding: var(--sw-1) var(--sw-4);
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
    white-space: nowrap;
  }
</style>
