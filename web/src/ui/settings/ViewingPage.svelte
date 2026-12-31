<!--
  Settings → Viewing: how events and boxes are shown on every device signed in to this
  server. A drawn example that follows the choices; Boxes: things that aren't moving,
  labels, boxes on grid tiles; Plain motion: faint mark, listed or hidden, and the switch for whether it lights grid
  tiles; Camera text, drawn on every camera's picture (`TextOverlayEditor.svelte`); and the footnote naming what
  each device still chooses. Each control saves at once (`viewing-rows.ts`, which Settings → Server's Time format shares),
  its line under its row; every device follows through the mirror and `viewingRules`. The writes belong to this page:
  leaving it, or the sign-in or access changing, stops them.
-->
<script lang="ts">
  import './notifications.css';
  import CameraTextOff from './CameraTextOff.svelte';
  import TextOverlayEditor from './TextOverlayEditor.svelte';
  import { untrack } from 'svelte';
  import { useSession } from '../session-context';
  import { viewingBoxStyle } from '../viewing-rules';
  import type { SectionPageProps } from './pages';
  import { usePage } from './scope';
  import SectionPage from './SectionPage.svelte';
  import Segmented from './Segmented.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import { chooseExample, snapshotPictures, sourceLabel, type ChosenExample, type ExampleImage } from './example-choice';
  import ViewingExample from './ViewingExample.svelte';
  import { realViews, settledPicture, type ExampleShown } from './viewing-example';
  import { useViewingRows } from './viewing-rows';
  import { fieldValue, LABELS, NOT_MOVING, PLAIN_MOTION, TILE_BOXES, type ViewingField } from './viewing-writes';

  let { section }: SectionPageProps = $props();

  const session = useSession();
  const page = usePage();
  const { recorder, connection, catalog } = session;

  const admin = $derived($recorder?.session.role === 'admin');

  // The rows' writes, lines and reads (`viewing-rows.ts`).
  const rows = useViewingRows();
  const { view } = rows;
  const lines = $derived($view.lines);

  // The example's picture: chosen once when the page opens and the catalog is known, kept while the rules change,
  // and chosen again only by Refresh. Each choice has `CHOOSE_MS`; the first one's starts when the page opens, so a
  // catalog or mirror that never comes ends in the illustration too. The time up or the page left
  // settles it at once. A camera the catalog no longer holds takes its picture with it.
  const CHOOSE_MS = 10_000;
  let example = $state.raw<ExampleShown>({ kind: 'choosing' });
  let choosing = $state(false);
  /** The choice under way, and the timer that ends it; the first is made with the page, before anything is asked. */
  let chooser: AbortController | null = null;
  let chooserTimer: ReturnType<typeof setTimeout> | undefined;
  /** The decoded picture shown, closed once another replaces it or the page goes. */
  let held: ExampleImage | null = null;
  let chosenOnce = false;
  const analysis = $derived($recorder?.info.capabilities.includes('analysis.v1') ?? false);

  /** A new choice's lifetime: `CHOOSE_MS` from now, after which it settles as the illustration. */
  function newChoice(): AbortController {
    chooser?.abort();
    clearTimeout(chooserTimer);
    const controller = new AbortController();
    chooser = controller;
    choosing = true;
    chooserTimer = setTimeout(() => settle(controller, null), CHOOSE_MS);
    return controller;
  }
  const firstChoice = newChoice();

  /** Ends the choice `controller` with what it found (null: the illustration), unless a newer one has replaced it. */
  function settle(controller: AbortController, chosen: ChosenExample | null) {
    if (chooser !== controller) {
      chosen?.image.close();
      return;
    }
    controller.abort();
    clearTimeout(chooserTimer);
    chooser = null;
    choosing = false;
    show(chosen && {
      kind: 'real', ...realViews(chosen.image, chosen.boxes, chosen.snapshotId), picture: settledPicture(chosen.image),
      cameraId: chosen.cameraId, cameraName: cameraName(chosen.cameraId) ?? '', atUs: chosen.atUs,
    }, chosen?.image ?? null);
  }

  /** Shows `next` (null: the illustration), letting go of the picture it replaces once the canvases have painted. */
  function show(next: ExampleShown | null, image: ExampleImage | null) {
    const before = held;
    held = image;
    example = next ?? { kind: 'illustration' };
    if (before && before !== image) setTimeout(() => before.close(), 0);
  }

  /** The camera's name in the catalog as it is now, or null for one it doesn't hold. */
  const cameraName = (id: string) => $catalog?.find((camera) => camera.id === id)?.name ?? null;
  /** Calls `then` once the catalog confirms the camera gone, so the choice stops reading it. */
  function cameraGone(id: string, then: () => void): () => void {
    let told = false;
    return catalog.subscribe((cameras) => {
      if (told || cameras === null || cameras.some((camera) => camera.id === id)) return;
      told = true;
      then();
    });
  }

  function chooseAgain(controller = newChoice()) {
    const info = $recorder?.info;
    if (!info || controller.signal.aborted) return;
    const client = session.client;
    void chooseExample({
      incidents: (query, signal) => client.incidents(query, signal),
      tracks: (id, query, signal) => client.cameraTracks(id, query, signal),
      picture: snapshotPictures(client.origin, window.devicePixelRatio || 1),
    }, {
      analysis: info.capabilities.includes('analysis.v1'), stillSamples: info.capabilities.includes('tracks.still_samples'),
      classes: info.classes, named: cameraName, gone: cameraGone,
    }, controller.signal).then((chosen) => settle(controller, chosen));
  }
  $effect(() => {
    if (!admin || $catalog === null || !$recorder || chosenOnce) return;
    chosenOnce = true;
    untrack(() => chooseAgain(firstChoice));
  });
  // The example's camera removed: the illustration at once, Refresh still offered; a choice under way passes it by.
  $effect(() => {
    const cameras = $catalog;
    if (example.kind !== 'real' || cameras === null) return;
    const cameraId = example.cameraId;
    if (!cameras.some((camera) => camera.id === cameraId)) untrack(() => show(null, null));
  });
  $effect(() => () => {
    chooser?.abort();
    chooser = null;
    clearTimeout(chooserTimer);
    held?.close();
    held = null;
  });
  const exampleLabel = $derived.by(() => {
    if (example.kind === 'choosing') return '';
    if (example.kind === 'illustration') return sourceLabel(null, 0, 'UTC');
    const name = cameraName(example.cameraId) ?? example.cameraName;
    return sourceLabel({ cameraName: name, atUs: example.atUs }, session.serverNowUs(), $recorder?.info.timezone ?? 'UTC');
  });

  const value = $derived($view.shown?.value ?? null);
  const style = $derived(value ? viewingBoxStyle(value) : null);
  const plainMotion = $derived(value?.plain_motion ?? 'faint');
  const tilesOn = $derived((value?.plain_motion_tiles ?? 'off') === 'on');
  const down = $derived($connection.down);
  const off = (field: ViewingField) => !value || down || !!$view.unread[field];
</script>

{#snippet segmented(field: ViewingField, title: string, options: readonly { readonly value: string; readonly label: string }[])}
  <fieldset class="seg-field" disabled={off(field)}>
    <span class="name" id="viewing-{field}-title">{title}</span>
    <Segmented name="viewing-{field}" labelledby="viewing-{field}-title" {options}
      value={value ? fieldValue(field, value) : null}
      onchange={(next) => rows.change(field, next)} data-viewing-control={field} />
  </fieldset>
{/snippet}

<SectionPage {section}>
  <div class="viewing" data-viewing-page data-viewing-version={$view.shown?.version ?? ''}>
    <SettingsGroup title="Boxes" name="boxes">
      {#if style}
        <ViewingExample {style} motionLightsTiles={tilesOn && plainMotion !== 'hidden'}
          shown={example} label={exampleLabel} refreshable={analysis} refreshing={choosing} onrefresh={() => chooseAgain()} />
      {/if}
      <SettingsRow id="not-moving" title="Not moving" stack
        help="Faint keeps a parked car from competing with someone walking past it."
        line={lines.not_moving?.line ?? null} onlineaction={(kind) => rows.act('not_moving', kind)}>
        {#snippet control()}{@render segmented('not_moving', 'Not moving', NOT_MOVING)}{/snippet}
      </SettingsRow>
      <SettingsRow id="not-moving-labels" title="Labels when not moving"
        help="Off keeps parked cars and other things that sit still quiet. Point at a box to see its label."
        line={lines.not_moving_labels?.line ?? null} onlineaction={(kind) => rows.act('not_moving_labels', kind)}>
        {#snippet control()}
          <input type="checkbox" role="switch" class="switch" aria-label="Labels when not moving"
            data-viewing-control="not_moving_labels" disabled={off('not_moving_labels') || value?.not_moving === 'hidden'}
            checked={style?.stillLabels === 'on'}
            onchange={(event) => rows.change('not_moving_labels', event.currentTarget.checked ? 'on' : 'off')} />
        {/snippet}
      </SettingsRow>
      <SettingsRow id="labels" title="Labels" stack help="PERSON, or PERSON 91%."
        line={lines.labels?.line ?? null} onlineaction={(kind) => rows.act('labels', kind)}>
        {#snippet control()}{@render segmented('labels', 'Labels', LABELS)}{/snippet}
      </SettingsRow>
      <SettingsRow id="tile-boxes" title="Boxes on grid tiles" stack
        help="Labels too on tiles 480 px wide and wider. Smaller tiles never show boxes."
        line={lines.tile_boxes?.line ?? null} onlineaction={(kind) => rows.act('tile_boxes', kind)}>
        {#snippet control()}{@render segmented('tile_boxes', 'Boxes on grid tiles', TILE_BOXES)}{/snippet}
      </SettingsRow>
    </SettingsGroup>

    <SettingsGroup title="Plain motion" name="plain-motion"
      footnote="Each device still chooses whether boxes are shown, for which classes, and the live hold: in the Boxes menu or Settings → This device.">
      <SettingsRow id="plain-motion" title="Motion with no person, vehicle or animal" stack
        help="Wind in the trees, shadows. Faint mark: a faint tick on the camera’s timeline, not in Events. Listed: also in Events, with a Motion filter. Hidden: not shown anywhere."
        line={lines.plain_motion?.line ?? null} onlineaction={(kind) => rows.act('plain_motion', kind)}>
        {#snippet control()}{@render segmented('plain_motion', 'Plain motion', PLAIN_MOTION)}{/snippet}
      </SettingsRow>
      <SettingsRow id="plain-motion-tiles" title="Plain motion lights tiles"
        help={plainMotion === 'hidden'
          ? 'Plain motion is hidden, so it lights no tile.'
          : 'Off, only a person, vehicle or animal outlines a camera’s tile. On, plain motion outlines it too, more faintly, with MOTION.'}
        line={lines.plain_motion_tiles?.line ?? null} onlineaction={(kind) => rows.act('plain_motion_tiles', kind)}>
        {#snippet control()}
          <input type="checkbox" role="switch" class="switch" aria-label="Plain motion lights tiles" data-viewing-control="plain_motion_tiles"
            disabled={off('plain_motion_tiles')} checked={tilesOn}
            onchange={(event) => rows.change('plain_motion_tiles', event.currentTarget.checked ? 'on' : 'off')} />
        {/snippet}
      </SettingsRow>
    </SettingsGroup>
  </div>
  {#if admin}<div data-settings-row="camera-text"><TextOverlayEditor>
    {#snippet cameraAction()}
      <CameraTextOff label="Turn Off on All Cameras…" title="Turn off the text cameras add to their video" cameras={($catalog ?? []).filter(({ enabled }) => enabled)} {page} />
    {/snippet}
  </TextOverlayEditor></div>{/if}
</SectionPage>

<style>
  .seg-field {
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
  }

  /* The control's name for a screen reader: the row's title, which is drawn beside it. */
  .name {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }

  .viewing :global(fieldset:disabled .nf-seg-option) {
    opacity: 0.55;
    cursor: default;
  }

  .viewing :global(fieldset:disabled .nf-seg-option input) {
    cursor: default;
  }

  .switch {
    flex: none;
    width: 20px;
    height: 20px;
    margin: 0;
    accent-color: var(--sw-accent);
  }

  /* The browser's own checkbox, which base.css takes for a drawn switch by its role. */
  .switch:not(:disabled):is(:hover, :focus-visible) {
    filter: brightness(1.6);
    scale: 1.15;
  }

  .switch:checked:not(:disabled):is(:hover, :focus-visible) {
    accent-color: var(--sw-accent-hover);
    filter: none;
  }

  /* A finger's target on a phone or a coarse pointer. */
  @media (pointer: coarse), (max-width: 699px) {
    /* The row's control column shrinks to its content, so the choices would wrap their words: take the full width. */
    .seg-field {
      width: 100%;
    }

    .viewing :global(.nf-seg) {
      display: flex;
      width: 100%;
    }

    .viewing :global(.nf-seg-option) {
      flex: 1;
      min-height: var(--sw-hit-touch);
    }
  }
</style>
