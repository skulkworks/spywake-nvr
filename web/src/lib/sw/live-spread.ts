/**
 * Which connection each camera's live pictures come on, by the rule the apps have (`LiveSpread` in `LiveConnections.swift`).
 * A lost packet holds up everything behind it on its connection, for longer the more that one carries, so the cameras are
 * spread by what they are expected to send.
 */

/** Sets the number of live connections (1 to 4) on this device, for a comparison. Read as the page loads. */
export const CONNECTIONS_KEY = 'sw.live.connections';
/** The most connections the normal rule opens. */
export const MOST = 3;
/** The most a server with `media.connections` lets one window hold. */
const ALLOWED = 4;
/**
 * One connection for each of these bits a second. A line that lost a packet now and then carried 3 Mb/s on one connection
 * without falling behind, and 10 Mb/s with seconds of it.
 */
export const SHARE = 3_000_000;

/** The number set under `CONNECTIONS_KEY`; undefined for none, or one that can't be. */
export function setConnections(storage: () => Pick<Storage, 'getItem'>): number | undefined {
  try {
    const set = Number(storage().getItem(CONNECTIONS_KEY));
    return Number.isInteger(set) && set >= 1 && set <= ALLOWED ? set : undefined;
  } catch { return undefined; }
}

export class LiveSpread {
  /** Whether the server allows more than one. */
  several = false;
  /** A camera keeps its place while anything shows it (`keep`), unless its connection fails early (`forget`). */
  readonly places = new Map<string, number>();

  constructor(private readonly set?: number) {}

  get limit() { return this.several ? this.set ?? MOST : 1; }

  /** How many connections a grid that wants this much gets when it opens. */
  needed(wanted: ReadonlyMap<string, number>) {
    const total = [...wanted.values()].reduce((sum, bits) => sum + bits, 0);
    return Math.min(this.limit, Math.max(1, wanted.size), this.several && this.set !== undefined ? this.limit : Math.max(1, Math.ceil(total / SHARE)));
  }

  /**
   * Places the cameras of `wanted` anew where they carry more than they did when they got theirs: a grid that opened with its
   * small streams has them on fewer connections. On as many as they need they stay, if that is hardly worse than a new spread.
   */
  respread(wanted: ReadonlyMap<string, number>, out: ReadonlySet<number> = new Set(), held: ReadonlySet<number> = new Set()) {
    const { places } = this, before = new Map(places);
    const most = () => {
      const load = new Map<number, number>();
      for (const [camera, bits] of wanted) load.set(places.get(camera) ?? 0, (load.get(places.get(camera) ?? 0) ?? 0) + bits);
      return Math.max(0, ...load.values());
    };
    const was = most(), few = new Set([...wanted.keys()].map((camera) => places.get(camera))).size < this.needed(wanted);
    for (const camera of wanted.keys()) places.delete(camera);
    this.place(wanted, out, held);
    if (few || was > most() * 1.5) return;
    for (const [camera, number] of before) places.set(camera, number);
  }

  /**
   * Gives each camera of `wanted` (with the bits a second it is expected to send) that has none a place. `out`: connections
   * not to use now. `held`: those open already, which are used before another is opened.
   */
  place(wanted: ReadonlyMap<string, number>, out: ReadonlySet<number> = new Set(), held: ReadonlySet<number> = new Set()) {
    const { limit, places } = this;
    const load = new Map<number, number>();
    for (const [camera, bits] of wanted) {
      const number = places.get(camera);
      if (number !== undefined) load.set(number, (load.get(number) ?? 0) + bits);
    }
    const needed = this.needed(wanted);
    const free = Array.from({ length: limit }, (_, index) => index + 1).filter((number) => !load.has(number) && !out.has(number));
    for (const number of [...free.filter((each) => held.has(each)), ...free.filter((each) => !held.has(each))]) {
      if (load.size < needed) load.set(number, 0);
    }
    if (!load.size) load.set(1, 0);
    // The large ones first, evenly, and the small ones into what is left.
    const fresh = [...wanted].filter(([camera]) => !places.has(camera)).sort(([, a], [, b]) => b - a);
    for (const [camera, bits] of fresh) {
      // Of two that carry as much, one that is open.
      const [number, carried] = [...load].sort(([a, x], [b, y]) => x - y || Number(held.has(b)) - Number(held.has(a)) || a - b)[0];
      places.set(camera, number);
      load.set(number, carried + bits);
    }
  }

  /** Only the cameras of `present` keep a place: one that comes back later goes where there is room then. */
  keep(present: ReadonlySet<string | undefined>) {
    for (const camera of this.places.keys()) if (!present.has(camera)) this.places.delete(camera);
  }

  forget(number: number) {
    for (const [camera, place] of this.places) if (place === number) this.places.delete(camera);
  }
}
