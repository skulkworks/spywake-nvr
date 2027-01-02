<script lang="ts">
  // The camera screen's tools, in the Mac app's order: Boxes, Performance figures, Full
  // screen, Timeline, Events, with the top bar's icons (`grid-icons.ts`). They stand in the bar over the picture, or
  // in the overlay's own row where there is no bar (a phone). A phone held upright keeps the Timeline alone: the rest
  // are in the timeline's ⋯ menu. In the bar each of them stands exactly where the grid's bar has it (WindowBar): the
  // place of a tool only the grid has, or of one this camera hasn't, stays empty. A button with the keyboard's focus looks
  // like one under the pointer: no ring.
  import type { Snippet } from 'svelte';
  import { AREA_WORDS } from './area-search';
  import { fullScreenButton, ICONS } from './grid-icons';
  import { toggleName } from './camera-screen';
  import type { SoundButton } from './camera-sound';
  import { fullScreenAvailable, toggleFullScreen } from './keys';
  import { useSession } from './session-context';
  import { LEVELS_ARROW } from './settings/sound-levels';
  import { camerasSettingsShown } from './settings-cameras';
  import { TALK } from './talk';

  let {
    shown, place, gear, sound = null, onsound, soundKey = true, levels = null, onlevels, talk = null, ontalk, area = null, onarea, boxes = null, onboxes, performance = null, performanceOff = false, fullScreen = true, timeline = null, events = null, onperformance, ontimeline, onevents,
    timelineButton = $bindable(), eventsButton = $bindable(),
  }: {
    /** The overlay is shown: hidden, no button takes the Tab. */
    shown: boolean;
    /** In the bar (plain icons), in the overlay's row (round glass buttons), or a phone held upright (Timeline alone). */
    place: 'bar' | 'row' | 'phone';
    /** The bar's settings button, first of all. */
    gear?: Snippet;
    /** The camera's sound, right after the settings; null without a button, `room` for its empty place. */
    sound?: SoundButton | 'room' | null;
    onsound?: () => void;
    /** M turns it on and off here: not in the Events player, where it is plain motion's. */
    soundKey?: boolean;
    /** The arrow beside it, for as long as there is one: its panel open. */
    levels?: { readonly open: boolean } | null;
    onlevels?: (button: HTMLElement) => void;
    /** Talking through the camera, right after its sound: the bar open or shut, grey while somebody else talks; `room` away from live, null without a button. */
    talk?: { readonly open: boolean; readonly look: 'plain' | 'on' | 'grey' } | 'room' | null;
    ontalk?: () => void;
    /** Search an area, on or off; null where it can't be, and on a phone held upright, whose ⋯ menu has it. */
    area?: boolean | null;
    onarea?: () => void;
    /** The Boxes button: boxes drawn, its menu open, and what it says of itself; null without a menu to open. */
    boxes?: { readonly on: boolean; readonly open: boolean; readonly title: string } | null;
    onboxes?: (button: HTMLElement) => void;
    /** Each one's state, or null where the screen has none. */
    performance?: boolean | null;
    /** Away from live: the figures are the live picture's, so their button is greyed out. */
    performanceOff?: boolean;
    /** Not in the Events player, whose picture isn't the page. */
    fullScreen?: boolean;
    timeline?: boolean | null;
    events?: boolean | null;
    onperformance?: () => void;
    ontimeline?: () => void;
    onevents?: () => void;
    timelineButton?: HTMLButtonElement;
    eventsButton?: HTMLButtonElement;
  } = $props();

  const canFullScreen = fullScreenAvailable();
  let full = $state(document.fullscreenElement !== null);
  $effect(() => {
    const changed = () => { full = document.fullscreenElement !== null; };
    document.addEventListener('fullscreenchange', changed);
    return () => document.removeEventListener('fullscreenchange', changed);
  });
  const fullButton = $derived(fullScreenButton(full));
  const tab = $derived(shown ? undefined : -1);
  const bar = $derived(place === 'bar');
  const kind = $derived(bar ? 'bar-tool' : 'tool');
  // The grid's bar ends with Arrange and, for those who may hide cameras, the eye in a group of its own. Events takes
  // the last of them; the tools between it and the timeline that aren't here are `empty` places.
  const recorder = useSession().recorder;
  const eye = $derived(bar && camerasSettingsShown($recorder));
  const empty = $derived(Number(timeline === null) + Number(eye || events === null));
</script>

{#snippet eventsTool()}
  {#if events !== null}
    <button type="button" class={[kind, { 'bar-opener': eye, on: events }]} bind:this={eventsButton} aria-label={toggleName('events', events)} title="{toggleName('events', events)} (V)" tabindex={tab} onclick={onevents} data-events-button>
      <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.sidePanel} /></svg>
    </button>
  {/if}
{/snippet}

<div class="tools {place}" style:--empty={empty} style:--no-boxes={Number(!boxes)} style:--no-figures={Number(performance === null)}>
  <div class="bar-group main" class:ends={!eye}>
    {#if gear}<span class="gear" class:slack={!sound && !talk && area === null}>{@render gear()}</span>{/if}
    {#if sound || talk || area !== null}
      <span class={['pair', { slack: gear }]} style:--has-sound={Number(!!sound)} style:--has-levels={Number(!!levels)} style:--has-talk={Number(!!talk)} style:--has-area={Number(area !== null)}>
        {#if sound === 'room'}
          <span class={[kind, 'room']} aria-hidden="true" data-sound-room></span>
        {:else if sound}
          <!-- Greyed it can still be pressed: it says why there is no sound, which a phone has no other way to show. -->
          <button type="button" class={[kind, { silent: sound.why }]} aria-label={sound.why ? `Sound. ${sound.why}` : 'Sound'} aria-pressed={sound.why ? undefined : sound.on} aria-disabled={sound.why ? 'true' : undefined} title={sound.why ?? (soundKey ? 'Sound (M)' : 'Sound')} tabindex={tab} onclick={onsound} data-sound-button>
            <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={sound.on ? ICONS.sound : ICONS.soundOff} /></svg>
          </button>
        {/if}
        {#if levels}
          <button type="button" class={[kind, 'levels']} aria-label={LEVELS_ARROW} aria-haspopup="dialog" aria-expanded={levels.open} title={LEVELS_ARROW} tabindex={tab} onclick={(event) => onlevels?.(event.currentTarget)} data-sound-levels-button>
            <svg class="opens" viewBox="0 0 12 12" aria-hidden="true"><path d="M3 4.5 6 7.5 9 4.5" /></svg>
          </button>
        {/if}
        {#if talk && talk !== 'room'}
          <button type="button" class={[kind, 'talk', { grey: talk.look === 'grey' }]} aria-label={TALK} aria-pressed={talk.open} title={TALK} tabindex={tab} onclick={ontalk} data-talk-button>
            <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.talk} /></svg>
          </button>
        {:else if talk}
          <span class={[kind, 'room']} aria-hidden="true"></span>
        {/if}
        {#if area !== null}
          <button type="button" class={kind} aria-label={AREA_WORDS.button} aria-pressed={area} title={AREA_WORDS.button} tabindex={tab} onclick={onarea} data-area-button>
            <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.searchArea} /></svg>
          </button>
        {/if}
      </span>
    {/if}
    {#if boxes}
      <button type="button" class={[kind, 'boxes', 'bar-opener', { off: !boxes.on }]} aria-label={boxes.on ? 'Boxes' : 'Boxes off'} aria-haspopup="dialog" aria-expanded={boxes.open} title={boxes.title} tabindex={tab} onclick={(event) => onboxes?.(event.currentTarget)} data-boxes-button>
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={boxes.on ? ICONS.boxes : ICONS.boxesOff} /></svg><svg class="opens" viewBox="0 0 12 12" aria-hidden="true"><path d="M3 4.5 6 7.5 9 4.5" /></svg>
      </button>
    {/if}
    {#if place !== 'phone'}
      {#if performance !== null}
        <button type="button" class={kind} aria-label="Performance figures" aria-pressed={performance} disabled={performanceOff} title="Performance figures (I)" tabindex={tab} onclick={onperformance} data-performance-button>
          <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.performance} /></svg>
        </button>
      {/if}
      {#if fullScreen && canFullScreen}
        <button type="button" class={kind} aria-label={fullButton.label} title="{fullButton.label} (F)" tabindex={tab} onclick={() => toggleFullScreen()} data-full-screen-button>
          <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={fullButton.icon} /></svg>
        </button>
      {/if}
    {/if}
    {#if timeline !== null}
      <button type="button" class={[kind, { on: timeline }]} bind:this={timelineButton} aria-label={toggleName('timeline', timeline)} title="{toggleName('timeline', timeline)} (T)" tabindex={tab} onclick={ontimeline} data-timeline-button>
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d={ICONS.timeline} /></svg>
      </button>
    {/if}
    {#if !eye}{@render eventsTool()}{/if}
  </div>
  {#if eye}<div class="bar-group last">{@render eventsTool()}</div>{/if}
</div>

<style>
  .tools {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--sw-3);
  }

  .bar,
  .tools:not(.bar) .bar-group {
    display: contents;
  }

  .gear {
    display: flex;
  }

  /* The room of what isn't here comes after the settings, or after the speaker. The grid has Home and Away after its
     settings, as wide as it was last (HomeAway): the speaker stands in that room, so the settings stay where they are. */
  .bar .slack {
    margin-right: calc(max(0px, var(--sw-mode-w, 0px) - var(--sound-w, 0px)) + var(--no-boxes) * (var(--bar-opener) + var(--no-figures) * var(--bar-tool)));
  }

  .pair {
    flex: none;
    display: flex;
    gap: 2px;
  }

  .bar .pair {
    --levels-w: 20px;
    --sound-w: calc((var(--has-sound) + var(--has-talk) + var(--has-area)) * var(--bar-tool) + var(--has-levels) * var(--levels-w));
    gap: 0;
  }

  .bar .levels {
    width: var(--levels-w);
  }

  .bar .boxes {
    margin-right: calc(var(--no-figures) * var(--bar-tool));
  }

  .bar .ends {
    margin-right: calc(var(--empty) * var(--bar-tool));
  }

  .bar .last {
    width: var(--bar-opener);
    margin-left: calc(var(--empty) * var(--bar-tool));
  }

  /* Short of room the empty places go first. */
  :global([data-fit~='slots']) .bar :is(.bar-group, .gear, .pair, .boxes) {
    width: auto;
    margin: 0;
  }

  /* What the row or the bar gives up when it is short of room, as measured (CameraScreen, CameraTitleBar). */
  :global([data-fit~='performance']) [data-performance-button],
  :global([data-fit~='full-screen']) [data-full-screen-button] {
    display: none;
  }

  .tool {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--sw-hit-pointer);
    height: var(--sw-hit-pointer);
    padding: 0;
    border: 0;
    border-radius: var(--sw-r-pill);
    background: var(--sw-glass-strong);
    color: var(--sw-text);
    cursor: pointer;
    touch-action: manipulation;
    transition: background var(--sw-t-micro) var(--sw-ease-out), color var(--sw-t-micro) var(--sw-ease-out);
  }

  .tool:is([aria-pressed="true"], .on) {
    color: var(--sw-accent);
  }

  .tool:disabled {
    color: var(--sw-text-3);
    cursor: default;
  }

  .tool.off {
    color: var(--sw-text-2);
  }

  .tools .room {
    visibility: hidden;
  }

  .tools .silent {
    color: var(--sw-text-3);
    cursor: default;
  }

  .tools .talk.grey {
    color: var(--sw-text-3);
  }

  .tool:not(:disabled, .silent):is(:hover, :focus-visible),
  .tool[aria-expanded="true"] {
    background: var(--sw-control-hover);
  }

  .ic {
    width: 20px;
    height: 20px;
    flex: none;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  @media (pointer: coarse) {
    .tool {
      width: var(--sw-hit-touch);
      height: var(--sw-hit-touch);
    }

    .bar .pair {
      --levels-w: 32px;
    }

    /* A phone held upright: drawn 32 px inside its 44 px. */
    .phone .tool,
    .phone .tool:not(:disabled):is(:hover, :focus-visible) {
      position: relative;
      background: transparent;
    }

    .phone .tool::before {
      content: '';
      position: absolute;
      inset: 6px;
      border-radius: var(--sw-r-pill);
      background: var(--sw-glass-strong);
      pointer-events: none;
      transition: background var(--sw-t-micro) var(--sw-ease-out);
    }

    .phone .tool:is(:hover, :focus-visible)::before {
      background: var(--sw-control-hover);
    }

    .phone .ic {
      position: relative;
      z-index: 1;
    }
  }

  /* The Boxes button opens a panel, and its chevron says so: wider by that much. */
  .tool:has(.opens) {
    width: auto;
    padding: 0 var(--sw-3);
    gap: var(--sw-1);
  }

  .tool.levels {
    width: 28px;
    padding: 0;
  }

  @media (pointer: coarse) {
    .tool.levels {
      width: 32px;
    }

    .phone .tool.levels::before {
      inset-inline: 2px;
    }
  }

  .opens {
    position: relative;
    z-index: 1;
    flex: none;
    width: 10px;
    height: 10px;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  @media (prefers-reduced-motion: reduce) {
    .tool {
      transition: none;
    }
  }
</style>
