import { describe, expect, it } from 'vitest';
import { placeIn, withPlace } from '../src/ui/events-place';

const place = { principal: 'p1', key: 'k', pages: 3, scrollTop: 188 };

describe('the events list’s place in its history entry', () => {
  it('is written beside whatever else the entry keeps, and read back for the same sign-in and list', () => {
    const state = withPlace({ swPrevious: 'grid' }, place);
    expect(state).toEqual({ swPrevious: 'grid', swEventsPlace: place });
    expect(placeIn(state, 'p1', 'k')).toEqual({ pages: 3, scrollTop: 188 });
  });

  it('is not used for another sign-in or another list', () => {
    const state = withPlace(null, place);
    expect(placeIn(state, 'p2', 'k')).toBeNull();
    expect(placeIn(state, 'p1', 'other')).toBeNull();
  });

  it('ignores an entry without one, or with a damaged one', () => {
    expect(placeIn(null, 'p1', 'k')).toBeNull();
    expect(placeIn({ swEventsPlace: { principal: 'p1', key: 'k', pages: 'x', scrollTop: 1 } }, 'p1', 'k')).toBeNull();
    expect(placeIn({ swEventsPlace: { principal: 'p1', key: 'k', pages: 0, scrollTop: -1 } }, 'p1', 'k')).toBeNull();
  });
});
