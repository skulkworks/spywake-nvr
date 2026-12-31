/** Whether two plain records hold the same values, or both are nothing: what is unchanged is not sent again, since each message draws the picture again. */
export function sameFields<T extends object>(a: T | null | undefined, b: T | null | undefined): boolean {
  if (!a || !b) return (a ?? null) === (b ?? null);
  const keys = Object.keys(a) as (keyof T)[];
  return keys.length === Object.keys(b).length && keys.every((key) => a[key] === b[key]);
}
