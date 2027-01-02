<script lang="ts" module>
  import type { EventRow } from './events';

  /** A row's menu that is open: which row, where, and what the focus goes back to. */
  export type OpenRowMenu = { readonly id: string; readonly at: { readonly x: number; readonly y: number }; readonly opener: HTMLElement };
</script>

<script lang="ts">
  // An event's right-click menu, in the Events list and in a camera's own (`event-row-menu.ts`). The list opens and saves; sharing its picture is
  // done here. The picture is asked for as the menu opens, so it is there when Share is pressed: browsers share only just after a press.
  import ActionMenu, { type MenuItem } from './ActionMenu.svelte';
  import { snapshotFileName } from './camera-save';
  import { decodeBitmap, snapshotFetcher } from './events/thumbs';
  import { rowEntries, rowRuns, sharedWidth } from './event-row-menu';
  import { sharePicture, sharesPictures } from './share-picture';
  import { ICONS } from './grid-icons';
  import { useSession } from './session-context';

  let { menu, row, cameraName, timeZone, saves, onopen, onsave, onsend, onfailed, onclose }: {
    menu: OpenRowMenu;
    row: EventRow;
    cameraName: string;
    /** The server's, for the picture's name. */
    timeZone: string;
    saves: boolean;
    onopen: (row: EventRow) => void;
    onsave: (row: EventRow) => void;
    /** Opens the sheet that sends it with a link; missing where this person can't. */
    onsend?: (row: EventRow) => void;
    /** The picture couldn't be shared, in words. */
    onfailed: (text: string) => void;
    onclose: () => void;
  } = $props();

  const session = useSession();
  const shares = $derived(row.snapshot !== null && sharesPictures());
  let picture: ReturnType<typeof readPicture> | null = null;
  $effect(() => {
    if (!shares || picture) return;
    picture = readPicture();
    picture.catch(() => {});
  });

  /** The whole picture as a PNG, which every app takes, named as a snapshot is. */
  async function readPicture(): Promise<{ readonly blob: Blob; readonly name: string }> {
    const name = snapshotFileName(cameraName, row.startUs, timeZone), snapshot = row.snapshot!;
    const reply = await snapshotFetcher(session.client.origin)(snapshot.id, sharedWidth(snapshot), null);
    if (!reply.ok) throw new Error(`The server answered ${reply.status}`);
    const bitmap = await decodeBitmap(reply.blob);
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    canvas.getContext('2d')!.drawImage(bitmap as ImageBitmap, 0, 0);
    bitmap.close();
    return { blob: await canvas.convertToBlob({ type: 'image/png' }), name };
  }

  async function share() {
    const failed = onfailed;
    const file = await picture!.catch(() => null);
    if (!file || !await sharePicture(file.blob, file.name)) failed('The picture could not be shared. Try again.');
  }

  const items = $derived.by(() => {
    const runs = rowRuns(row, { open: onopen, save: onsave, link: onsend, share: () => void share() });
    return rowEntries({ saves, shares, sends: onsend !== undefined }).map((entry): MenuItem => ({ ...entry, icon: ICONS[entry.id], run: runs[entry.id] }));
  });
</script>

<ActionMenu label={row.headline} {items} at={menu.at} opener={menu.opener} {onclose} data-event-menu={row.id} />
