/** True in every build but `vite build --mode release` (the shipped build), set by Vite's `define`; see `test-hooks.ts`. */
declare const __SW_TEST_HOOKS__: boolean;

/** The schemas checked by name and what they reach, made by `web/api-schemas.ts`. A name not in its list doesn't compile. */
declare module 'virtual:api-schemas/page' {
  const schemas: Record<(typeof import('../api-schemas').CHECKED.page)[number], import('./lib/sw/schema-check').Schema>;
  export default schemas;
}
declare module 'virtual:api-schemas/media' {
  const schemas: Record<(typeof import('../api-schemas').CHECKED.media)[number], import('./lib/sw/schema-check').Schema>;
  export default schemas;
}
