// The confirm sheet's connection guard, rendered as the server renders it with a stand-in
// session: its main button is off while the event socket is down or access is being checked, and Cancel never is.
import { describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import type { Access } from '../src/ui/session';
import Harness from './harness/ConfirmSheetHarness.svelte';

function sheet(down: boolean, access: Access, busy = false) {
  const body = render(Harness, { props: { down, access, busy } }).body;
  const button = (words: string) => {
    const tag = body.match(new RegExp(`(<button[^>]*>)(<!--[^>]*-->)*${words}`))?.[1];
    if (!tag) throw new Error(`No button saying ${words}.`);
    return { disabled: /\sdisabled(=|\s|>)/.test(tag) };
  };
  return { confirm: button('Delete Older Footage'), cancel: button('Cancel'), offline: body.includes('data-sheet-offline') };
}

describe('confirmation sheets have a connection guard', () => {
  it('the main button is off while the socket is down or access is checked; Cancel always works, also while a request is out', () => {
    expect(sheet(false, 'current')).toEqual({ confirm: { disabled: false }, cancel: { disabled: false }, offline: false });
    expect(sheet(true, 'current')).toEqual({ confirm: { disabled: true }, cancel: { disabled: false }, offline: true });
    expect(sheet(false, 'checking')).toEqual({ confirm: { disabled: true }, cancel: { disabled: false }, offline: false });
    expect(sheet(false, 'check-failed').confirm.disabled).toBe(true);
    expect(sheet(false, 'current', true)).toEqual({ confirm: { disabled: true }, cancel: { disabled: false }, offline: false });
  });
});
