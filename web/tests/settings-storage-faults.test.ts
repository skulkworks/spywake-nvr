// A storage location's fault in `/status` in words. Each code gives its row's tag and line, with the time it
// began, and its banner's lead; a row without one (an older server) keeps today's words.
import { describe, expect, it } from 'vitest';
import type { Space } from '../src/lib/sw/api';
import { AWAY_LINE, awayBanner, FAULTS, faultLine, faultTag } from '../src/ui/settings/storage';

describe('a location’s fault in words', () => {
  const ID = '00000000-0000-4000-8000-0000000000a1';
  const away = (fault: Space['fault']): Space => ({
    id: ID, mounted: false, used_bytes: null, free_bytes: null, footage_bytes: null, estimated_days: null, write_bytes_per_second: null,
    volume_id: null, footage_partial: true, written_24h_bytes: null, images_bytes: null, fault,
  });
  const clock = (ms: number) => `at ${ms}`;

  it('each code gives the row its tag, its line with the time it began, and the banner its lead', () => {
    const lines: Record<string, string> = {};
    for (const code of Object.keys(FAULTS)) {
      const space = away({ code, since_us: 5_000_000 });
      expect(faultTag(space), code).toBe(FAULTS[code].tag);
      const line = faultLine(space, true, clock)!;
      expect(line, code).toContain('at 5000');
      expect(line, code).toMatch(/Nothing is deleted from it while it’s away\.$/);
      lines[code] = line;
      expect(awayBanner('Barn drive', [], [], space.fault).lead, code).toBe(FAULTS[code].lead('Barn drive'));
    }
    expect(Object.keys(FAULTS).sort()).toEqual(['checking', 'full', 'index_not_mounted', 'io_error', 'not_answering', 'not_mounted', 'not_writable']);
    expect(new Set(Object.values(lines)).size).toBe(Object.keys(FAULTS).length);
    expect(lines.full).toBe('Its drive has been full since at 5000. Nothing is deleted from it while it’s away.');
    expect(awayBanner('Barn drive', [], [], { code: 'not_writable', since_us: 1 }).lead).toBe('The server can’t write to “Barn drive”.');
  });

  it('the images and index rows say the fault without the footage’s last sentence', () => {
    expect(faultLine(away({ code: 'not_answering', since_us: 5_000_000 }), false, clock)).toBe('Its drive hasn’t answered since at 5000.');
  });

  it('an older server’s row (no fault) keeps today’s words; an unknown code says it isn’t available', () => {
    for (const space of [away(undefined), away(null)]) {
      expect(faultTag(space)).toBe('Not connected');
      expect(faultLine(space, true, clock)).toBe(AWAY_LINE);
      expect(faultLine(space, false, clock)).toBeNull();
      expect(awayBanner('Barn drive', [], [], space.fault).lead).toBe('“Barn drive” isn’t connected.');
    }
    const odd = away({ code: 'something_new', since_us: 5_000_000 });
    expect(faultTag(odd)).toBe('Not available');
    expect(faultLine(odd, true, clock)).toBe('Not available since at 5000. Nothing is deleted from it while it’s away.');
    expect(awayBanner('Barn drive', [], [], odd.fault).lead).toBe('“Barn drive” isn’t available.');
  });
});
