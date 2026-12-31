import schemas from 'virtual:api-schemas/media';
import { checker } from './schema-check';

export const valid = checker(schemas);
