import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import type { Plugin } from 'vite';

const DOCUMENT = join(import.meta.dirname, '../crates/sw-api/generated/openapi.json');
const REF = '#/components/schemas/';

/** The replies checked by name, by who checks them: the page (`schema.ts`) or the media worker (`media-schema.ts`). */
export const CHECKED = {
  page: ['Activity', 'ActivityDays', 'CameraTracks', 'CoverageSummary', 'Event', 'IncidentItem', 'IncidentPage', 'IncidentSearchPage', 'MovementPage', 'Snapshot', 'TrackDetail'],
  media: ['MediaReply'],
} as const;

/** What the checker (`src/lib/sw/schema-check.ts`) doesn't read. Any other keyword is kept. */
const UNREAD = new Set(['description', 'format', 'default', 'minLength', 'maxLength', 'writeOnly', 'prefixItems']);

type Node = Record<string, unknown>;

/** `names` and every schema they reach, without what the checker doesn't read. */
export function checkedSchemas(all: Node, names: readonly string[]): Node {
  const kept: Node = {};
  const strip = (value: unknown): unknown => {
    if (Array.isArray(value)) return value.map(strip);
    if (value === null || typeof value !== 'object') return value;
    return Object.fromEntries(Object.entries(value).filter(([key]) => !UNREAD.has(key)).map(([key, item]) => {
      if (key === '$ref') add((item as string).slice(REF.length));
      // The names of properties are not keywords, and the values of `enum` and `const` are not schemas.
      if (key === 'properties') return [key, Object.fromEntries(Object.entries(item as Node).map(([name, property]) => [name, strip(property)]))];
      return [key, key === 'enum' || key === 'const' ? item : strip(item)];
    }));
  };
  function add(name: string) {
    if (Object.hasOwn(kept, name)) return;
    if (!Object.hasOwn(all, name)) throw new Error(`openapi.json has no schema "${name}"`);
    kept[name] = null; // A schema may reach itself.
    kept[name] = strip(all[name]);
  }
  names.forEach(add);
  return kept;
}

/** `virtual:api-schemas/<page or media>`: the schemas of `CHECKED`, from the server's own description at each build. */
export function apiSchemas(): Plugin {
  const prefix = '\0virtual:api-schemas/';
  return {
    name: 'sw-api-schemas',
    resolveId: (id) => (`\0${id}`.startsWith(prefix) ? `\0${id}` : undefined),
    load(id) {
      if (!id.startsWith(prefix)) return;
      this.addWatchFile(DOCUMENT);
      const names = CHECKED[id.slice(prefix.length) as keyof typeof CHECKED];
      return `export default ${JSON.stringify(checkedSchemas(JSON.parse(readFileSync(DOCUMENT, 'utf8')).components.schemas, names))}`;
    },
  };
}
