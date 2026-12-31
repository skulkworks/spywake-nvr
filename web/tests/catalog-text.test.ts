// A camera's saved text reaches the grid and the camera screen without a reload: the published catalog is replaced when
// only a camera's text overlays changed (Driveway's saved text showed the old name and time).
import { describe, expect, it } from 'vitest';
import type { TextOverlay } from '../src/lib/sw/api';
import { sameCatalog, type CatalogCamera } from '../src/ui/cameras';

const camera = (textOverlays?: TextOverlay[]): CatalogCamera => ({ id: 'a', name: 'Driveway', enabled: true, state: 'active', ...(textOverlays ? { textOverlays } : {}) });

describe('sameCatalog', () => {
  it('sees a change to a camera’s text overlays', () => {
    const before = camera([{ template: '{name}', anchor: 'top_left' } as unknown as TextOverlay]);
    const after = camera([{ template: '{time} {date}', anchor: 'bottom_right' } as unknown as TextOverlay]);
    expect(sameCatalog([before], [after])).toBe(false);
    expect(sameCatalog([before], [camera([{ template: '{name}', anchor: 'top_left' } as unknown as TextOverlay])])).toBe(true);
    expect(sameCatalog([camera()], [camera([])])).toBe(false);
  });
});
