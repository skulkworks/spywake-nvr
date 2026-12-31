import schemas from 'virtual:api-schemas/page';
import { checker } from './schema-check';

export const valid = checker(schemas);
