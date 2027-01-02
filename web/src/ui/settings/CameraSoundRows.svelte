<!--
  Settings → a camera → Recording → "Microphone": Off, Live only or Live and recorded, for this camera alone,
  never from a preset, a copy or "all cameras"; the warning that stands beside the choice, with What to Know; and who can
  hear it. A camera without one says so, with nothing to choose. While there is recorded sound it can be deleted, and
  turning the recording off asks whether to.
-->
<script lang="ts">
  import './notifications.css';
  import { onDestroy } from 'svelte';
  import { get } from 'svelte/store';
  import type { Camera, SoundMode } from '../../lib/sw/api';
  import { describe } from '../../lib/sw/control';
  import { itemIn } from '../mirror-items';
  import { anySound, asksToDelete, DELETE_SOUND, deleteSound, RECORDED_SOUND_CAPABILITY } from '../recorded-sound';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { cameraAdapter, soundChange } from './camera-writes';
  import { useSettings } from './context';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { isForbidden, ItemWriter, type EngineContext, type Item, type Outcome } from './engine';
  import { outcomeLine, SAVING, type RowLine } from './lines';
  import { allowedNames } from './people';
  import Segmented from './Segmented.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import { NO_MICROPHONE, soundChoices, SOUND_FACTS, SOUND_HELP, SOUND_OFF_OFFERED, SOUND_WARNING, soundLabel, soundMode, soundTrouble, withoutMicrophone } from './sound';

  let { cameraId, context }: { cameraId: string; context: EngineContext } = $props();

  const session = useSession();
  const { entries, footage, health, recorder } = session;
  const { connection } = useSettings();

  // svelte-ignore state_referenced_locally
  const id = cameraId;
  const mirrored = $derived(itemIn($entries, 'camera', id));
  // svelte-ignore state_referenced_locally
  const writer = new ItemWriter<Camera>(cameraAdapter(session.client, id, () => itemIn(get(entries), 'camera', id)), context, itemIn(get(entries), 'camera', id));

  let shown = $state.raw<Item<Camera> | null>(writer.shown);
  let line = $state.raw<RowLine | null>(null);
  let pending = $state.raw<{ readonly mode: SoundMode; readonly outcome: Outcome<Camera> } | null>(null);
  let saving = $state(false);
  let telling = $state(false);
  let gen = 0;

  $effect(() => {
    if (mirrored) writer.observe(mirrored);
    shown = writer.shown;
  });

  const mode = $derived<SoundMode>(soundMode(shown?.value.sound));
  const disabled = $derived(!shown || $connection.down);
  const streams = $derived($health.get(id)?.streams);
  const heard = $derived(streams?.main?.sound);
  /** The camera says it has sound: it is asked for its streams either way, and lists it with them. */
  const offered = $derived(!!heard?.offered);
  const trouble = $derived(mode === 'off' ? null : soundTrouble(heard));
  const none = $derived(mode !== 'off' && withoutMicrophone(streams));
  const hearers = $derived(allowedNames($entries, id, 'sound'));

  async function save(next: SoundMode, baseline = writer.begin()) {
    if (disabled || !shown) return;
    const turn = ++gen;
    const from = mode;
    saving = true;
    pending = null;
    line = { tone: 'info', text: SAVING };
    const fallback = shown.value;
    const outcome = await writer.save(baseline, soundChange(next));
    if (turn !== gen) return;
    saving = false;
    shown = writer.shown;
    if (outcome.kind === 'saved') {
      line = null;
      if (from === 'recorded' && mode !== 'recorded') {
        if (!some) some = await look() === true;
        if (!here.signal.aborted) asking = asksToDelete(from, mode, some);
      }
      return;
    }
    if (outcome.kind === 'conflict' || outcome.kind === 'refused') pending = { mode: next, outcome };
    line = outcomeLine(outcome, { say: (value) => soundLabel(value.sound), shown: writer.shown?.value ?? fallback, words: {} });
  }

  // What was recorded so far. It is looked for when the page opens, and once a minute while sound is recorded and there is none yet.
  const records = $derived($recorder?.info.capabilities.includes(RECORDED_SOUND_CAPABILITY) ?? false);
  const LOOK_MS = 60_000, GONE_MS = 2_000, GONE_LOOKS = 60;
  let some = $state(false);
  let asking = $state(false);
  let deleting = $state(false);
  let deleteLine = $state.raw<RowLine | null>(null);
  const here = new AbortController();
  onDestroy(() => here.abort());
  const oldest = () => {
    const held = get(footage)?.get(id);
    return { main: held?.main?.earliest_us ?? null, sub: held?.sub?.earliest_us ?? null };
  };
  const look = (untilUs = session.serverNowUs()) => anySound(session.client, id, oldest(), untilUs, here.signal);
  const known = $derived($footage !== null);
  $effect(() => {
    if (!records || !known || $connection.down || some) return;
    const again = async () => { if (await look()) some = true; };
    void again();
    if (mode !== 'recorded') return;
    const timer = setInterval(() => void again(), LOOK_MS);
    return () => clearInterval(timer);
  });
  async function removeSound() {
    if (deleting) return;
    deleting = true;
    deleteLine = null;
    const askedUs = session.serverNowUs();
    const result = await deleteSound(session.client, id);
    asking = false;
    if (!result.ok) {
      deleting = false;
      if (isForbidden(result)) void session.checkAccess();
      else deleteLine = { tone: 'bad', text: result.kind === 'network' ? 'The server could not be reached, so nothing was deleted. Try again.' : describe(result) };
      return;
    }
    deleteLine = { tone: 'info', text: DELETE_SOUND.deleting };
    // It goes on in the background: looked for until what there was is gone. What is recorded from now on stays.
    for (let looks = 0; looks < GONE_LOOKS && !here.signal.aborted && await look(askedUs) !== false; looks++) await new Promise((done) => setTimeout(done, GONE_MS));
    if (here.signal.aborted) return;
    some = await look() === true;
    deleteLine = null;
    deleting = false;
  }

  function onLineAction(kind: NonNullable<RowLine['action']>['kind']) {
    const last = pending;
    if (!last) return;
    if (kind === 'change-to' && last.outcome.kind === 'conflict' && last.outcome.current) void save(last.mode, last.outcome.current);
    else if (kind === 'try-again') void save(last.mode);
  }
</script>

{#if none}
<SettingsRow id="camera-sound" title="Microphone" help={NO_MICROPHONE} />
{:else}
<SettingsRow id="camera-sound" stack title="Microphone" help={mode === 'off' && offered ? SOUND_OFF_OFFERED : SOUND_HELP[mode]} {line} onlineaction={onLineAction}>
  {#snippet control()}
    <span id="camera-sound-name" hidden>Microphone</span>
    <fieldset disabled={disabled || saving} data-camera-sound={mode}>
      <Segmented name="camera-sound-{id}" labelledby="camera-sound-name" options={soundChoices(records)} value={mode} onchange={(next) => void save(next)} />
    </fieldset>
  {/snippet}
  {#snippet detail()}
    {#if trouble}<span class="trouble" data-camera-sound-state>{trouble}</span>{/if}
  {/snippet}
</SettingsRow>
<div class="care" data-sound-warning>
  <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M10 3.4 17.4 16.4H2.6zM10 8v4M10 14.2v.1" /></svg>
  <span>{SOUND_WARNING} <button type="button" class="sw-link" data-sound-know onclick={() => { telling = true; }}>What to Know</button></span>
</div>
{#if mode !== 'off'}
  <SettingsRow id="camera-hearers" title="Who can hear it" help="Admins, and the people you allow. Seeing a camera doesn’t include hearing it." href="/settings/people">
    {#snippet control()}<span class="val" data-camera-hearers>{hearers}</span>{/snippet}
  </SettingsRow>
{/if}
{/if}
{#if records && some}
  <SettingsRow id="camera-recorded-sound" title={DELETE_SOUND.title} help={DELETE_SOUND.help} line={deleteLine}>
    {#snippet control()}<button type="button" class="nf-btn nf-small" disabled={$connection.down || deleting} aria-busy={deleting} data-delete-sound onclick={() => { asking = true; }}>{DELETE_SOUND.button}</button>{/snippet}
  </SettingsRow>
{/if}

{#if asking}
  <ConfirmSheet name="delete-sound" title={DELETE_SOUND.question} confirm={DELETE_SOUND.confirm} cancel={DELETE_SOUND.keep} danger busy={deleting}
    onconfirm={() => void removeSound()} oncancel={() => { asking = false; }}>
    <p>{DELETE_SOUND.text}</p>
  </ConfirmSheet>
{/if}

{#if telling}
  <SettingsDialog title="Sound: What to Know" name="sound-know" wide onclose={() => { telling = false; }}>
    <div class="facts">
      <p>This isn’t legal advice, and it isn’t complete.</p>
      {#each SOUND_FACTS as fact (fact.place)}
        <p><strong>{fact.place}</strong> {#each fact.parts as part, index (index)}{#if typeof part === 'string'}{part}{:else}<a class="sw-link" href={part.href} target="_blank" rel="noopener noreferrer">{part.text}</a>{/if}{/each}</p>
      {/each}
      <div class="buttons"><button type="button" class="done" data-autofocus onclick={() => { telling = false; }}>Done</button></div>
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

  .trouble {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-slow);
  }

  .care {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 12px var(--sw-6);
    border-top: 1px solid var(--sw-hairline);
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .care + :global(.row) {
    border-top: 1px solid var(--sw-hairline);
  }

  .ic {
    width: 20px;
    height: 20px;
    flex: none;
    fill: none;
    stroke: var(--sw-slow);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .care button {
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  .val {
    color: var(--sw-text-2);
  }

  .facts {
    font-size: var(--sw-size-small);
    line-height: 1.55;
    color: var(--sw-text-2);
  }

  .facts p {
    margin: 0 0 12px;
  }

  .facts strong {
    color: var(--sw-text);
    font-weight: var(--sw-weight-semibold, 600);
  }

  .facts a {
    color: var(--sw-accent);
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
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
    .care button {
      display: block;
      min-height: var(--sw-hit-touch);
    }

    .done {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
