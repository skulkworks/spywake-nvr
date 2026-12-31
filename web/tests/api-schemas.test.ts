// The schemas the page and the media worker carry (`api-schemas.ts`) say what the server's description says.
import { expect, it } from 'vitest';
import media from 'virtual:api-schemas/media';
import page from 'virtual:api-schemas/page';
import openapi from '../../crates/sw-api/generated/openapi.json';
import { CHECKED, checkedSchemas } from '../api-schemas';
import { checker } from '../src/lib/sw/schema-check';

const all = openapi.components.schemas as Record<string, object>;

it.each([['page', page, CHECKED.page], ['media', media, CHECKED.media]] as const)('%s: every checked schema and all it reaches, as the server has them', (_who, kept, names) => {
  const schemas = kept as Record<string, unknown>;
  expect(names.filter((name) => !schemas[name])).toEqual([]);
  const refs = [...JSON.stringify(kept).matchAll(/"\$ref":"#\/components\/schemas\/(\w+)"/g)].map((match) => match[1]);
  expect(refs.filter((name) => !schemas[name])).toEqual([]);
  // Nothing is there that the server doesn't say, and what is left out is text and limits the checker never read.
  for (const [name, schema] of Object.entries(schemas)) expect(all[name]).toMatchObject(schema as object);
  const lost = new Set<string>();
  const compare = (ours: unknown, theirs: unknown) => {
    if (theirs === null || typeof theirs !== 'object') return;
    for (const [key, value] of Object.entries(theirs)) {
      if (Object.hasOwn(ours as object, key)) compare((ours as Record<string, unknown>)[key], value);
      else lost.add(key);
    }
  };
  for (const [name, schema] of Object.entries(schemas)) compare(schema, all[name]);
  expect([...lost].filter((key) => !['description', 'format', 'default', 'minLength', 'maxLength', 'writeOnly', 'prefixItems'].includes(key))).toEqual([]);
});

it('a schema that is not there fails the build', () => {
  expect(() => checkedSchemas(all as Record<string, unknown>, ['Nothing'])).toThrow('no schema "Nothing"');
  expect(() => checkedSchemas({ A: { items: { $ref: '#/components/schemas/Gone' } } }, ['A'])).toThrow('no schema "Gone"');
});

it('a property named like a keyword is still checked, and a schema may reach itself', () => {
  const kept = checkedSchemas({ A: { description: 'text', type: 'object', properties: { format: { type: 'string', description: 'text' }, next: { $ref: '#/components/schemas/A' } } } }, ['A']);
  expect(kept).toEqual({ A: { type: 'object', properties: { format: { type: 'string' }, next: { $ref: '#/components/schemas/A' } } } });
  const valid = checker(kept as Record<'A', object>);
  expect(valid('A', { format: 'x', next: { format: 'y' } })).toBe(true);
  expect(valid('A', { next: { format: 1 } })).toBe(false);
});
