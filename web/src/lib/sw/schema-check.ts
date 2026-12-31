/** What the checker reads of a schema. A keyword added here must not be among `UNREAD` in `web/api-schemas.ts`. */
export type Schema = boolean | {
  $ref?: string;
  type?: string | string[];
  enum?: unknown[];
  const?: unknown;
  anyOf?: Schema[];
  oneOf?: Schema[];
  not?: Schema;
  required?: string[];
  properties?: Record<string, Schema | undefined>;
  additionalProperties?: Schema;
  items?: Schema;
  minItems?: number;
  maxItems?: number;
  uniqueItems?: boolean;
  minimum?: number;
  maximum?: number;
  exclusiveMinimum?: number;
  pattern?: string;
};

const patterns = new Map<string, RegExp>();
function patternMatches(source: string, value: string) {
  let pattern = patterns.get(source);
  if (!pattern) {
    pattern = new RegExp(source);
    patterns.set(source, pattern);
  }
  return pattern.test(value);
}

function matches(schemas: Record<string, Schema>, schema: Schema, value: unknown): boolean {
  if (typeof schema === 'boolean') return schema;
  if (schema.$ref && !matches(schemas, schemas[schema.$ref.slice('#/components/schemas/'.length)], value)) return false;
  if (schema.not !== undefined && matches(schemas, schema.not, value)) return false;
  if (schema.enum && !schema.enum.includes(value)) return false;
  if ('const' in schema && schema.const !== value) return false;
  if (schema.oneOf && schema.oneOf.filter((option) => matches(schemas, option, value)).length !== 1) return false;
  if (schema.anyOf && !schema.anyOf.some((option) => matches(schemas, option, value))) return false;
  if (schema.type) {
    const type = value === null ? 'null' : Array.isArray(value) ? 'array' : typeof value;
    if (![schema.type].flat().some((allowed) =>
      allowed === type || (allowed === 'integer' && Number.isSafeInteger(value)))) return false;
  }
  if (typeof value === 'number') {
    if (!Number.isFinite(value) || value < (schema.minimum ?? -Infinity) ||
        value > (schema.maximum ?? Infinity) || value <= (schema.exclusiveMinimum ?? -Infinity)) return false;
  }
  if (typeof value === 'string' && schema.pattern && !patternMatches(schema.pattern, value)) return false;
  if (Array.isArray(value)) {
    if (value.length > (schema.maxItems ?? Infinity) || value.length < (schema.minItems ?? 0)) return false;
    if (schema.uniqueItems && new Set(value.map((item) => JSON.stringify(item))).size !== value.length) return false;
    if (schema.items !== undefined && !value.every((item) => matches(schemas, schema.items!, item))) return false;
  } else if (value && typeof value === 'object') {
    if (schema.required?.some((key) => !Object.hasOwn(value, key))) return false;
    for (const [key, item] of Object.entries(value)) {
      const property = schema.properties && Object.hasOwn(schema.properties, key) ? schema.properties[key] : undefined;
      if (!matches(schemas, property ?? schema.additionalProperties ?? true, item)) return false;
    }
  }
  return true;
}

/** A check of protocol messages against `schemas`, the ones the server itself uses. */
export const checker = <Name extends string>(schemas: Record<Name, Schema>) =>
  (name: Name, value: unknown): boolean => matches(schemas, schemas[name], value);
