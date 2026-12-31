<!--
  Talking through an open camera: the bar its microphone button opens, with one large button that is
  held, and "Sam is talking" on the picture for everybody else. What shows when is `talk.ts`'s, and the apps' too. The bar is
  under the picture on a phone held upright, where a thumb reaches it, and at the picture's foot anywhere else. It is one
  element in both places, so that turning the phone doesn't end a talk.
-->
<script lang="ts">
  import { tick, untrack } from 'svelte';
  import { hearing } from '../lib/sw/hearing';
  import { askForMicrophone, followPermission, openMicrophone } from '../lib/sw/talk-microphone';
  import { deviceName } from './device-name';
  import { ICONS } from './grid-icons';
  import { pageVisible } from './page-visible';
  import { useSession } from './session-context';
  import { allowWords, SOUND_BACK_MS, SPOKEN_HINT, TalkBar, talkView, talkWire, unheldClick, type TalkState } from './talk';

  let { cameraId, offered, live, under, lift, sound, muted = $bindable(false) }: {
    cameraId: string;
    /** There is a button to open the bar with (`talkOffered`). */
    offered: boolean;
    /** The picture is the live one: who talks now is said on that alone. */
    live: boolean;
    /** Under the picture, not over it. */
    under: boolean;
    /** What stands at the picture's foot, in CSS px. */
    lift: number;
    /** The camera's sound: whether this person can hear it now, whether they do, and turning it on and off. */
    sound: { readonly can: boolean; readonly on: boolean; set(on: boolean): void };
    /** The sound is muted here for a talk. */
    muted?: boolean;
  } = $props();

  const { client, talking } = useSession();
  // The screen is made anew for each camera.
  const id = untrack(() => cameraId);

  let open = $state(false);
  let going = $state.raw<TalkState>({ phase: 'idle', note: null, sinceMs: 0, longestMs: 60_000, fresh: false });
  let loud = $state(0);
  let seconds = $state(0);
  let bar = $state<HTMLElement>();

  const talk = new TalkBar({
    wire: (on) => talkWire(client.talk(id), on),
    microphone: (ear) => {
      hearing.capture(true);
      const microphone = openMicrophone(ear);
      return { stop: () => { microphone.stop(); hearing.capture(false); } };
    },
    now: () => performance.now(),
    after: (ms, run) => { const timer = setTimeout(run, ms); return () => clearTimeout(timer); },
    changed: (next) => { going = next; },
    loud: (level) => { loud = level; },
    allow: (system) => allowWords(deviceName(navigator.userAgent, navigator.maxTouchPoints), system),
  });
  $effect(() => () => talk.dispose());

  const busy = $derived(going.phase !== 'idle');
  const other = $derived.by(() => { void going; return talk.other($talking.get(id)); });
  const view = $derived(talkView({ open, phase: going.phase, seconds, longestS: going.longestMs / 1_000, other: live ? other : null, note: going.note, heard: sound.on }));

  $effect(() => {
    if (going.phase !== 'talking') return;
    const { sinceMs } = going;
    const count = () => { seconds = Math.max(0, (performance.now() - sinceMs) / 1_000); };
    count();
    // The phone taps the thumb: now.
    navigator.vibrate?.(15);
    const timer = setInterval(count, 200);
    return () => clearInterval(timer);
  });

  // Heard at once, a person would hear themselves late, or the phone would howl beside the camera.
  $effect(() => {
    if (!busy) return;
    muted = true;
    hearing.hush(true);
    return () => {
      const back = setTimeout(() => { muted = false; hearing.hush(false); }, SOUND_BACK_MS);
      cancelBack = () => clearTimeout(back);
    };
  });
  let cancelBack = () => {};
  $effect(() => { if (busy) cancelBack(); });
  // Signed out, the camera screen stays and this goes.
  $effect(() => () => { cancelBack(); muted = false; hearing.hush(false); });

  // Letting go anywhere ends it, and so does leaving: another window, another tab, the page itself.
  let held: number | 'key' | null = null;
  function letGo() {
    held = null;
    talk.letGo();
  }
  function leave() {
    held = null;
    talk.left();
  }
  $effect(() => {
    if (!busy) return;
    const here = new AbortController(), { signal } = here, all = { capture: true, signal };
    const up = (event: PointerEvent) => { if (event.pointerId === held) letGo(); };
    window.addEventListener('pointerup', up, all);
    window.addEventListener('pointercancel', up, all);
    // On a Mac nothing says that a key was let go while ⌘ is held.
    window.addEventListener('keyup', (event) => { if (held === 'key' && event.key.toLowerCase() === 'h') letGo(); }, all);
    window.addEventListener('keydown', (event) => { if (held === 'key' && ['Meta', 'Control', 'Alt'].includes(event.key)) letGo(); }, all);
    window.addEventListener('blur', leave, { signal });
    window.addEventListener('pagehide', leave, { signal });
    return () => here.abort();
  });
  $effect(() => { if (!pageVisible()) untrack(leave); });

  function hold(by: number | 'key') {
    if (view.bar === null || other || busy) return;
    held = by;
    talk.press('hold');
  }
  /** Without holding: the keyboard's focus and screen readers. */
  function toggle() {
    if (busy) letGo();
    else if (view.bar && !other) talk.press('press');
  }

  function onDown(event: PointerEvent & { currentTarget: HTMLElement }) {
    if (event.button !== 0 || !event.isPrimary) return;
    try { event.currentTarget.setPointerCapture(event.pointerId); } catch { /* a pointer no longer down */ }
    // Begun with a key, it ends with a press.
    if (busy) letGo();
    else hold(event.pointerId);
  }
  function onKey(event: KeyboardEvent) {
    if (event.key !== ' ' && event.key !== 'Enter') return;
    event.preventDefault();
    if (event.type !== 'keydown') return;
    event.stopPropagation();
    if (!event.repeat) toggle();
  }

  // The camera's sound comes on with the bar, since a conversation needs both, and goes back to how it was.
  let soundMine = false;
  // Turned off meanwhile and on again, it is the person's own.
  const hears = $derived(sound.on);
  $effect(() => { if (!hears) soundMine = false; });
  function start() {
    open = true;
    talk.open();
    if (sound.can && !sound.on) {
      soundMine = true;
      sound.set(true);
    }
    // After the sound, which only a press may turn on. An iPhone opens no microphone for a page that only plays.
    hearing.capture(true);
    void askForMicrophone().then((why) => {
      if (going.phase === 'idle') hearing.capture(false);
      if (open) talk.asked(why);
    });
  }
  $effect(() => { if (open) return followPermission(() => talk.asked(null)); });

  export function shut() {
    if (!open) return;
    const focused = bar?.contains(document.activeElement);
    held = null;
    talk.shut();
    open = false;
    if (soundMine && sound.on) sound.set(false);
    soundMine = false;
    if (focused) void tick().then(() => document.querySelector<HTMLElement>('[data-talk-button]')?.focus({ preventScroll: true }));
  }
  /** The microphone button. */
  export function press() { if (open) shut(); else start(); }
  export const isOpen = () => open;
  export const look = () => view.mic;
  /** H went down. */
  export function holdKey() { hold('key'); }

  $effect(() => { if (!offered) untrack(shut); });
  $effect(() => () => { if (soundMine && untrack(() => sound.on)) untrack(() => sound.set(false)); });
</script>

{#if view.pill}
  <span class="pill" class:under style:--lift="{lift}px" role="status" data-talk-pill><svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.talk} /></svg><span>{view.pill}</span></span>
{/if}

{#if view.bar}
  <div class="bar" class:under style:--lift="{lift}px" bind:this={bar} data-talk-bar={going.phase}>
    <button
      type="button"
      class="hold {view.bar.look}"
      aria-pressed={busy}
      aria-disabled={other ? 'true' : undefined}
      aria-describedby="talk-hint"
      onpointerdown={onDown}
      onlostpointercapture={(event) => { if (event.pointerId === held) letGo(); }}
      onclick={(event) => { if (unheldClick(event)) toggle(); }}
      onkeydown={onKey}
      onkeyup={onKey}
      oncontextmenu={(event) => event.preventDefault()}
      data-talk-hold
    >
      <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.talk} /></svg>
      <span class="words">{view.bar.hold}</span>
      {#if view.bar.time}
        <span class="time" data-talk-time>{view.bar.time}</span>
        <span class="level" style:--loud={loud} aria-hidden="true">{#each [7, 14, 21, 11, 17, 6] as height, index (index)}<i style:--h="{height}px"></i>{/each}</span>
      {/if}
    </button>
    <!-- Quiet while the microphone is on: a screen reader's voice would go to the camera. -->
    <p class="says" aria-live={busy ? 'off' : 'polite'} data-talk-under>{view.bar.under}</p>
    <span id="talk-hint" hidden>{SPOKEN_HINT}</span>
  </div>
{/if}

<style>
  /* Both are laid in the camera screen's own grid (CameraScreen): over the picture, or in the row under it. */
  .bar {
    grid-area: stage;
    align-self: end;
    justify-self: center;
    z-index: 3;
    box-sizing: border-box;
    width: min(340px, calc(100% - 24px));
    margin-bottom: calc(max(28px, env(safe-area-inset-bottom)) + var(--lift));
    padding: 12px;
    border-radius: 24px;
    background: var(--sw-glass-strong);
    backdrop-filter: blur(18px);
    -webkit-backdrop-filter: blur(18px);
    box-shadow: 0 0 0 1px var(--sw-hairline);
    /* An iPhone selects the words next to a finger that stays down, and takes the touch away for it. */
    user-select: none;
    -webkit-user-select: none;
    -webkit-touch-callout: none;
  }

  .bar.under {
    grid-area: talk;
    align-self: auto;
    justify-self: stretch;
    width: auto;
    margin: 0;
    padding: 12px max(12px, env(safe-area-inset-right)) 12px max(12px, env(safe-area-inset-left));
    border-radius: 0;
    background: var(--sw-chrome);
    backdrop-filter: none;
    -webkit-backdrop-filter: none;
    box-shadow: inset 0 -1px 0 var(--sw-hairline);
  }

  .hold {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 10px;
    width: 100%;
    min-height: 56px;
    padding: 10px 18px;
    border: 0;
    border-radius: 16px;
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-body);
    font-weight: var(--sw-weight-semibold);
    cursor: pointer;
    /* Held, a finger selects no words, opens no menu and scrolls nothing. */
    touch-action: none;
    user-select: none;
    -webkit-user-select: none;
    -webkit-touch-callout: none;
    transition: background var(--sw-t-micro) var(--sw-ease-out);
  }

  .hold.plain:is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  .hold.on {
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  .hold.grey {
    color: var(--sw-text-3);
  }

  .hold[aria-disabled='true'] {
    cursor: default;
  }

  .words {
    min-width: 0;
  }

  .time {
    font-variant-numeric: tabular-nums;
  }

  .ic {
    flex: none;
    width: 24px;
    height: 24px;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .level {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    height: 22px;
  }

  .level i {
    width: 3px;
    height: calc(var(--h) * (0.25 + 0.75 * var(--loud)));
    border-radius: 2px;
    background: currentColor;
    transition: height 60ms linear;
  }

  .says {
    margin: 8px 2px 0;
    text-align: center;
    font-size: var(--sw-size-caption);
    line-height: 1.4;
    color: var(--sw-text-2);
  }

  .pill {
    grid-area: stage;
    align-self: end;
    justify-self: start;
    z-index: 3;
    box-sizing: border-box;
    max-width: calc(100% - 24px);
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-height: 30px;
    margin: 0 0 calc(max(16px, env(safe-area-inset-bottom)) + var(--lift)) max(12px, env(safe-area-inset-left));
    padding: 2px 12px 2px 8px;
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-semibold);
    pointer-events: none;
  }

  .pill.under {
    margin: 0 0 8px 8px;
  }

  .pill .ic {
    width: 18px;
    height: 18px;
    color: var(--sw-accent);
  }

  .pill span {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  @media (prefers-reduced-motion: reduce) {
    .hold,
    .level i {
      transition: none;
    }

    .level i {
      height: calc(var(--h) * 0.6);
    }
  }
</style>
