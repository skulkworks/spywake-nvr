<!--
  Settings → a camera → Events → "Camera’s own events": Off, Watch only, Make events and Help detection with
  one help line each, saved through the camera's own ItemWriter (PUT /cameras/{id}), with the worker's state from
  health.camera_events in one line below and a link to the camera's web page when the status says it stopped.
-->
<script lang="ts">
  import { get } from 'svelte/store';
  import type { Camera, CameraEventsMode } from '../../lib/sw/api';
  import { itemIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import { cameraEventsLabel, CAMERA_EVENTS_MODES, cameraEventsStatus } from './camera-events';
  import { cameraWebPage } from './camera-facts';
  import { cameraAdapter, cameraEventsChange } from './camera-writes';
  import { useSettings } from './context';
  import { ItemWriter, type EngineContext, type Item, type Outcome } from './engine';
  import { outcomeLine, SAVING, type RowLine } from './lines';
  import SettingsRow from './SettingsRow.svelte';

  let { cameraId, context, canWrite }: {
    cameraId: string;
    context: EngineContext;
    canWrite: () => boolean;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const { entries, health } = session;
  const { connection } = settings;

  // svelte-ignore state_referenced_locally
  const id = cameraId;
  const mirrored = $derived(itemIn($entries, 'camera', id));
  // svelte-ignore state_referenced_locally
  const writer = new ItemWriter<Camera>(cameraAdapter(session.client, id, () => itemIn(get(entries), 'camera', id)), context, itemIn(get(entries), 'camera', id));

  let shown = $state.raw<Item<Camera> | null>(writer.shown);
  let line = $state.raw<RowLine | null>(null);
  let pending = $state.raw<{ readonly mode: CameraEventsMode; readonly outcome: Outcome<Camera> } | null>(null);
  let saving = $state(false);
  let gen = 0;

  $effect(() => {
    if (mirrored) writer.observe(mirrored);
    shown = writer.shown;
  });

  const mode = $derived<CameraEventsMode>(shown?.value.camera_events ?? 'off');
  const status = $derived(cameraEventsStatus($health.get(id)?.camera_events, mode));
  const webPage = $derived(cameraWebPage(shown?.value));
  const disabled = $derived(!shown || $connection.down);

  async function save(next: CameraEventsMode, baseline = writer.begin()) {
    if (!canWrite() || !shown) return;
    const turn = ++gen;
    saving = true;
    pending = null;
    line = { tone: 'info', text: SAVING };
    const fallback = shown.value;
    const outcome = await writer.save(baseline, cameraEventsChange(next));
    if (turn !== gen) return;
    saving = false;
    shown = writer.shown;
    if (outcome.kind === 'saved') {
      line = null;
      return;
    }
    if (outcome.kind === 'conflict' || outcome.kind === 'refused') pending = { mode: next, outcome };
    line = outcomeLine(outcome, {
      say: (value) => cameraEventsLabel(value.camera_events),
      shown: writer.shown?.value ?? fallback,
      words: {},
    });
  }

  function onLineAction(kind: NonNullable<RowLine['action']>['kind']) {
    const last = pending;
    if (!last) return;
    if (kind === 'change-to' && last.outcome.kind === 'conflict' && last.outcome.current) {
      void save(last.mode, last.outcome.current);
    } else if (kind === 'try-again') {
      void save(last.mode);
    }
  }
</script>

<SettingsRow id="camera-events" stack title="Camera’s own events" {line} onlineaction={onLineAction}>
  {#snippet control()}
    <fieldset class="modes" disabled={disabled || saving} data-camera-events-control>
      <legend class="sr-only">Camera’s own events</legend>
      {#each CAMERA_EVENTS_MODES as option (option.value)}
        <label class="mode" data-camera-events-option={option.value}>
          <input
            type="radio"
            name="camera-events-{id}"
            value={option.value}
            checked={mode === option.value}
            onchange={() => { if (option.value !== mode) void save(option.value); }}
            data-camera-events-radio={option.value}
          />
          <span class="copy">
            <span class="name">{option.label}</span>
            <span class="help">{option.help}</span>
          </span>
        </label>
      {/each}
    </fieldset>
  {/snippet}
  {#snippet detail()}
    {#if status}
      <p class="status" class:stopped={status.stopped} data-camera-events-status={status.stopped ? 'stopped' : 'ok'}>
        {status.text}
        {#if status.stopped && webPage}
          {' '}<a class="web-link sw-link" href={webPage} target="_blank" rel="noopener noreferrer" data-camera-events-web-page>Camera’s Web Page</a>
        {/if}
      </p>
    {/if}
  {/snippet}
</SettingsRow>

<style>
  .modes {
    margin: 0;
    padding: 0;
    border: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sw-3);
    min-width: min(360px, 100%);
  }

  .mode {
    display: flex;
    align-items: flex-start;
    gap: var(--sw-3);
    color: var(--sw-text);
    cursor: pointer;
  }

  .modes:disabled .mode {
    opacity: 0.5;
    cursor: default;
  }

  input[type='radio'] {
    margin-top: 2px;
    accent-color: var(--sw-accent);
  }

  .copy {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .name {
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .help {
    font-size: var(--sw-size-caption);
    line-height: 1.4;
    color: var(--sw-text-2);
  }

  .status {
    margin: var(--sw-2) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .status.stopped {
    color: var(--sw-slow);
  }

  .web-link {
    color: var(--sw-accent);
    font-weight: var(--sw-weight-medium);
    text-decoration: none;
    white-space: nowrap;
  }

  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }

  @media (pointer: coarse) {
    .mode,
    .web-link {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
