<!--
  Settings → a camera → Recording → "Speaker": Off or On, for this camera alone, with Check Again and why
  it can't be talked through or was turned off; then its volume, who can talk, and who did. A camera without a speaker has none
  of it.
-->
<script lang="ts">
  import { onDestroy, type Snippet } from 'svelte';
  import { get } from 'svelte/store';
  import type { Camera, SpeakerMode, Talk } from '../../lib/sw/api';
  import { itemIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { streamFor } from '../tile-state';
  import { formatDayLabel, formatTime } from '../timeline/timezone';
  import { cameraAdapter, speakerChange } from './camera-writes';
  import { useSettings } from './context';
  import { ItemWriter, type EngineContext, type Item, type Outcome } from './engine';
  import { outcomeLine, SAVING, type RowLine } from './lines';
  import { allowedNames } from './people';
  import Segmented from './Segmented.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import {
    CHECK_AGAIN, goesOn, LAST_TALKED, lasted, SPEAKER_CHECK_FAILED, SPEAKER_CHECKING, SPEAKER_CHOICES, SPEAKER_HELP, SPEAKER_NOT_REACHED, speakerLabel, speakerMode,
    speakerRow, WHO_TALKS,
  } from './speaker';

  let { cameraId, context, volume }: { cameraId: string; context: EngineContext; /** The camera's own Speaker volume. */ volume?: Snippet } = $props();

  const session = useSession();
  const { entries, health, recorder, talking } = session;
  const { connection } = useSettings();
  const page = new AbortController();
  onDestroy(() => page.abort());

  // svelte-ignore state_referenced_locally
  const id = cameraId;
  const mirrored = $derived(itemIn($entries, 'camera', id));
  // svelte-ignore state_referenced_locally
  const writer = new ItemWriter<Camera>(cameraAdapter(session.client, id, () => itemIn(get(entries), 'camera', id)), context, itemIn(get(entries), 'camera', id));

  let shown = $state.raw<Item<Camera> | null>(writer.shown);
  let line = $state.raw<RowLine | null>(null);
  let pending = $state.raw<{ readonly mode: SpeakerMode; readonly outcome: Outcome<Camera> } | null>(null);
  let saving = $state(false);
  let gen = 0;

  $effect(() => {
    if (mirrored) writer.observe(mirrored);
    shown = writer.shown;
  });

  const mode = $derived<SpeakerMode>(speakerMode(shown?.value.speaker));
  const disabled = $derived(!shown || $connection.down);
  const camera = $derived($health.get(id));
  const live = $derived(camera !== undefined && streamFor(camera).state === 'live');

  let checking = $state(false);
  /** Check Again was pressed here. */
  let asked = $state(false);
  let failed = $state<string | null>(null);
  const row = $derived(speakerRow({ speaker: camera?.speaker, live, asked: asked && !checking }));

  async function check() {
    checking = true;
    asked = true;
    failed = null;
    const answer = await session.client.checkSpeaker(id, page.signal);
    if (page.signal.aborted) return;
    checking = false;
    if (!answer.ok) failed = SPEAKER_CHECK_FAILED;
    else if (answer.value.state === 'unknown') failed = SPEAKER_NOT_REACHED;
  }

  async function save(next: SpeakerMode, baseline = writer.begin()) {
    if (disabled || !shown) return;
    const turn = ++gen;
    saving = true;
    pending = null;
    line = { tone: 'info', text: SAVING };
    const fallback = shown.value;
    const outcome = await writer.save(baseline, speakerChange(next));
    if (turn !== gen) return;
    saving = false;
    shown = writer.shown;
    if (outcome.kind === 'saved') {
      line = null;
      return;
    }
    if (outcome.kind === 'conflict' || outcome.kind === 'refused') pending = { mode: next, outcome };
    line = outcomeLine(outcome, { say: (value) => speakerLabel(value.speaker), shown: writer.shown?.value ?? fallback, words: {} });
  }

  function onLineAction(kind: NonNullable<RowLine['action']>['kind']) {
    const last = pending;
    if (!last) return;
    if (kind === 'change-to' && last.outcome.kind === 'conflict' && last.outcome.current) void save(last.mode, last.outcome.current);
    else if (kind === 'try-again') void save(last.mode);
  }

  // The log: read as the page opens, and again when somebody begins or stops talking here.
  let talks = $state.raw<readonly Talk[]>([]);
  let more = $state<string | null>(null);
  let reading = false;
  let telling = $state(false);
  const now = $derived($talking.get(id));
  async function read(cursor?: string) {
    const answer = await session.client.talks(id, { limit: 50, ...(cursor && { cursor }) }, page.signal);
    if (page.signal.aborted || !answer.ok) return;
    talks = cursor ? [...talks, ...answer.value.items] : answer.value.items;
    more = answer.value.next_cursor ?? null;
  }
  $effect(() => {
    void now?.since_us;
    void read();
  });
  async function readMore() {
    if (reading || !more) return;
    reading = true;
    await read(more);
    reading = false;
  }

  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const day = (us: number) => formatDayLabel(us, session.serverNowUs(), timeZone);
  const last = $derived.by(() => {
    const [talk] = talks;
    if (!talk) return LAST_TALKED.nobody;
    const today = day(talk.at_us) === day(session.serverNowUs());
    return `${talk.by_name}, ${today ? '' : `${day(talk.at_us)} `}${formatTime(talk.at_us, timeZone)}`;
  });
</script>

{#snippet again()}
  <span class="again">
    {#if checking}<span role="status">{SPEAKER_CHECKING}</span>
    {:else}
      {#if failed}<span class="trouble" role="status" data-speaker-check-failed>{failed}</span>{/if}
      <button type="button" class="sw-link" disabled={$connection.down} onclick={() => void check()} data-speaker-check>{CHECK_AGAIN}</button>
    {/if}
  </span>
{/snippet}

{#if row?.kind === 'words'}
  <SettingsRow id="camera-speaker" title="Speaker" help={row.line ?? undefined} detail={again} />
{:else if row}
  <SettingsRow id="camera-speaker" stack title="Speaker" help={SPEAKER_HELP[mode]} {line} onlineaction={onLineAction}>
    {#snippet control()}
      <span id="camera-speaker-name" hidden>Speaker</span>
      <fieldset disabled={disabled || saving} data-camera-speaker={mode}>
        <Segmented name="camera-speaker-{id}" labelledby="camera-speaker-name" options={SPEAKER_CHOICES} value={mode} onchange={(next) => void save(next)} />
      </fieldset>
    {/snippet}
    {#snippet detail()}
      {#if row.line}<span class="trouble" data-speaker-off>{row.line}</span>{/if}
      {@render again()}
    {/snippet}
  </SettingsRow>
{/if}
{@render volume?.()}
{#if row?.kind === 'choice' && mode === 'on'}
  <SettingsRow id="camera-talkers" title={WHO_TALKS.title} help={WHO_TALKS.help} href="/settings/people">
    {#snippet control()}<span class="val" data-camera-talkers>{allowedNames($entries, id, 'talk')}</span>{/snippet}
  </SettingsRow>
{/if}
{#if (row?.kind === 'choice' && mode === 'on') || talks.length > 0}
  <SettingsRow id="camera-talks" title={LAST_TALKED.title} help={LAST_TALKED.help}>
    {#snippet control()}
      {#if talks.length > 0}<button type="button" class="sw-link last" aria-haspopup="dialog" onclick={() => { telling = true; }} data-camera-talks>{last}</button>
      {:else}<span class="val" data-camera-talks>{last}</span>{/if}
    {/snippet}
  </SettingsRow>
{/if}

{#if telling}
  <SettingsDialog title={LAST_TALKED.heading} name="talks" onclose={() => { telling = false; }}>
    <ul class="log">
      {#each talks as talk (talk.at_us)}
        <li>
          <span class="name">{talk.by_name}</span><span class="time">{lasted(talk.duration_us, goesOn(talk, now))}</span>
          <span class="when">{day(talk.at_us)}, {formatTime(talk.at_us, timeZone)}{talk.by_device ? ` · ${talk.by_device}` : ''}</span>
        </li>
      {/each}
    </ul>
    <p class="note">{LAST_TALKED.note}</p>
    <div class="buttons">
      {#if more}<button type="button" class="done" onclick={() => void readMore()}>Show More</button>{/if}
      <button type="button" class="done" data-autofocus onclick={() => { telling = false; }}>Done</button>
    </div>
  </SettingsDialog>
{/if}

<style>
  fieldset {
    min-width: 0;
    margin: 0;
    padding: 0;
    border: 0;
  }

  fieldset:disabled {
    opacity: 0.6;
  }

  .trouble,
  .again {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .trouble {
    color: var(--sw-slow);
  }

  .again .trouble {
    margin: 0 0 var(--sw-1);
  }

  button.sw-link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  button.sw-link:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .last {
    text-align: right;
  }

  .val {
    color: var(--sw-text-2);
  }

  .log {
    max-height: min(50vh, 420px);
    margin: 0;
    padding: 0;
    overflow-y: auto;
    list-style: none;
    font-size: var(--sw-size-small);
  }

  .log li {
    display: grid;
    grid-template-columns: 1fr auto;
    gap: 2px var(--sw-5);
    padding: 10px 0;
  }

  .log li + li {
    border-top: 1px solid var(--sw-hairline);
  }

  .name {
    min-width: 0;
    overflow-wrap: anywhere;
    font-weight: var(--sw-weight-medium);
  }

  .time {
    color: var(--sw-text-2);
    font-variant-numeric: tabular-nums;
  }

  .when,
  .note {
    grid-column: 1 / -1;
    margin: 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .note {
    padding-top: var(--sw-4);
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
    margin-top: var(--sw-5);
  }

  .done {
    min-height: var(--sw-hit-pointer);
    padding: 0 16px;
    border: 0;
    border-radius: var(--sw-r-pill);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  .done:is(:hover, :focus-visible) {
    background: var(--sw-control-hover);
  }

  @media (pointer: coarse) {
    .done,
    button.sw-link {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
