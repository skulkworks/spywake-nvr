/**
 * Questions the page puts to the media worker, numbered so its answers can be matched: each is answered once, with
 * `none` when no answer comes within `waitMs`, or on `clear`.
 */
export class Asks<T> {
  private issued = 0;
  private readonly waiting = new Map<number, (value: T) => void>();

  constructor(private readonly none: T, private readonly waitMs: number) {}

  /** Sends a request numbered for this ask with `send`. */
  ask(send: (request: number) => void, waitMs = this.waitMs): Promise<T> {
    const request = ++this.issued;
    return new Promise((resolve) => {
      const finish = (value: T) => {
        clearTimeout(timer);
        this.waiting.delete(request);
        resolve(value);
      };
      const timer = setTimeout(() => finish(this.none), waitMs);
      this.waiting.set(request, finish);
      send(request);
    });
  }

  answer(request: number, value: T) { this.waiting.get(request)?.(value); }

  clear() { for (const finish of [...this.waiting.values()]) finish(this.none); }
}
