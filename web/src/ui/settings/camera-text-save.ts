// Saving camera text: the changes made on a page, one after the other, over whatever version the server has. The text is
// part of an item other settings are in too (Viewing's boxes and time format, a camera's name), so a refused version is
// only somebody else's change to the same text when that text isn't what the change was made on; else it is sent again.
import type { Camera, TextOverlay, TextOverlayStyle, Viewing } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { cameraPut, type CameraClient } from './camera-writes';
import type { Item } from './engine';
import { viewingBody, type ViewingClient } from './viewing-writes';

/** What can change. For a camera, `rows` is its own list or that it follows the defaults. */
export type TextChange = { readonly rows?: readonly TextOverlay[] | 'defaults'; readonly style?: TextOverlayStyle; readonly date?: string; readonly time?: string };
type Field = keyof TextChange;

export const CLASH = 'Someone changed this at the same time. Close this and make the change again.';
export const NOT_SAVED = 'This couldn’t be saved. Try again.';
/** A version that keeps moving is given up after this many. */
const TRIES = 4;

/** Whether two values say the same, however they are written: the server leaves out what isn't set, or says null. */
export function sameText(a: unknown, b: unknown): boolean {
  const plain = (value: unknown): unknown => {
    if (value === null || typeof value !== 'object') return typeof value === 'string' && /^#[0-9a-f]{6}$/i.test(value) ? value.toUpperCase() : value;
    if (Array.isArray(value)) return value.map(plain);
    const entries = Object.entries(value).map(([key, each]) => [key, plain(each)] as const).filter(([, each]) => each != null);
    return entries.length ? Object.fromEntries(entries.sort(([a], [b]) => (a < b ? -1 : 1))) : null;
  };
  return JSON.stringify(plain(a)) === JSON.stringify(plain(b));
}

/** Where the text is kept: Viewing, or a camera. */
export type TextSource<T> = {
  /** The item as this page has it. */
  mirrored(): Item<T> | null;
  read(): Promise<Result<Item<T>>>;
  write(on: Item<T>, change: TextChange): Promise<Result<Item<T>>>;
  /** The text in it, to compare. */
  text(value: T): { readonly [K in Field]?: unknown };
};

export class TextSaves<T> {
  private draft: TextChange = {};
  /** What of it the server has. */
  private saved: TextChange = {};
  private running?: Promise<void>;
  private failures: Partial<Record<Field, string>> = {};
  /** What the last save here answered, until the page has it too. */
  private held: Item<T> | null = null;

  /** `shown`: told the changes made here that the page's own item doesn't show yet. */
  constructor(private readonly source: TextSource<T>, private readonly shown: (draft: TextChange) => void = () => {}) {}

  /** The newest known. */
  private get item(): Item<T> | null {
    const mirrored = this.source.mirrored();
    return this.held && (!mirrored || this.held.version > mirrored.version) ? this.held : mirrored;
  }
  get version() { return this.item?.version ?? 0; }

  /** The page's item is newer now: a change it shows is let go. */
  arrived() {
    const mirrored = this.source.mirrored();
    if (this.running || !this.held || !mirrored || mirrored.version < this.held.version) return;
    this.held = null;
    this.saved = {};
    this.show({});
  }

  /** Shows `change` at once and saves it, after any still on its way. Returns why it couldn't be saved, or null. */
  async change(change: TextChange): Promise<string | null> {
    this.show({ ...this.draft, ...change });
    if (!this.running) {
      this.failures = {};
      this.running = this.run().finally(() => { this.running = undefined; this.arrived(); });
    }
    await this.running;
    return (Object.keys(change) as Field[]).map((field) => this.failures[field]).find((each) => each !== undefined) ?? null;
  }

  private show(draft: TextChange) {
    this.draft = draft;
    this.shown(draft);
  }

  private async run() {
    for (;;) {
      const left = (Object.keys(this.draft) as Field[]).filter((field) => this.draft[field] !== this.saved[field]);
      if (!left.length) return;
      const change = Object.fromEntries(left.map((field) => [field, this.draft[field]])) as TextChange;
      const failure = await this.send(change);
      if (failure === null) {
        this.saved = { ...this.saved, ...change };
        continue;
      }
      // What was saved before stays, and so does what was changed meanwhile in another field.
      const next = { ...this.draft } as Record<string, unknown>;
      for (const field of left) {
        this.failures[field] = failure;
        if (field in this.saved) next[field] = this.saved[field];
        else delete next[field];
      }
      this.show(next as TextChange);
    }
  }

  private async send(change: TextChange): Promise<string | null> {
    const from = this.item;
    if (!from) return NOT_SAVED;
    const before = this.source.text(from.value);
    for (let on = from, tries = 1; ; tries++) {
      const answer = await this.source.write(on, change).catch(() => null);
      if (answer?.ok) {
        this.held = answer.value;
        return null;
      }
      if (!answer || answer.kind !== 'api' || answer.status !== 412 || tries === TRIES) return NOT_SAVED;
      const now = await this.source.read().catch(() => null);
      if (!now?.ok) return NOT_SAVED;
      const text = this.source.text(now.value.value);
      if ((Object.keys(change) as Field[]).some((field) => !sameText(before[field], text[field]))) return CLASH;
      on = now.value;
    }
  }
}

const itemOf = <T>(result: Result<{ readonly version: number; readonly value: T }>): Result<Item<T>> =>
  result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;

/** The defaults every camera follows, in Viewing. */
export function viewingText(client: ViewingClient, mirrored: () => Item<Viewing> | null): TextSource<Viewing> {
  return {
    mirrored,
    read: async () => itemOf(await client.viewing()),
    write: async ({ version, value }, { rows, style, date, time }) => itemOf(await client.putViewing({
      ...viewingBody(value), ...(rows && rows !== 'defaults' && { default_text_overlays: [...rows] }),
      ...(style && { text_overlay_style: style }), ...(date && { date_pattern: date }), ...(time && { time_pattern: time }),
    }, `"${version}"`)),
    text: (value) => ({ rows: value.default_text_overlays, style: value.text_overlay_style, date: value.date_pattern, time: value.time_pattern }),
  };
}

/** A camera and the Viewing its text comes from while it follows the defaults. */
export type CameraWithDefaults = { readonly camera: Camera; readonly viewing: Item<Viewing> | null };

/** A camera's own text, or that it follows the defaults. */
export function cameraText(client: CameraClient & Pick<ViewingClient, 'viewing'>, id: string,
  mirrored: () => Item<Camera> | null, defaults: () => Item<Viewing> | null): TextSource<CameraWithDefaults> {
  const withDefaults = (item: Item<Camera>, viewing = defaults()): Item<CameraWithDefaults> => ({ version: item.version, value: { camera: item.value, viewing } });
  const answered = (result: Result<Item<Camera>>, viewing?: Item<Viewing> | null): Result<Item<CameraWithDefaults>> =>
    (result.ok ? { ...result, value: withDefaults(result.value, viewing) } : result);
  return {
    mirrored: () => { const item = mirrored(); return item && withDefaults(item); },
    read: async () => {
      const [camera, viewing] = await Promise.all([client.camera(id), client.viewing()]);
      return viewing.ok ? answered(itemOf(camera), { version: viewing.value.version, value: viewing.value.value }) : viewing;
    },
    write: async ({ version, value: { camera, viewing } }, { rows }) => answered(itemOf(await client.putCamera(id, {
      ...cameraPut(camera),
      ...(rows === 'defaults' ? { text_overlays_follow_defaults: true } : rows && { text_overlays: [...rows] }),
      // Its first own text is a copy of the defaults: only of the ones it was copied from.
      ...(rows !== 'defaults' && camera.text_overlays_follow_defaults && viewing && { text_overlays_viewing_version: viewing.version }),
    }, { match: `"${version}"` }))),
    text: ({ camera, viewing }) => ({ rows: camera.text_overlays_follow_defaults
      ? { follows: true, rows: viewing?.value.default_text_overlays } : { follows: false, rows: camera.text_overlays } }),
  };
}
