import { expect, it, vi } from 'vitest';
import { bodyLayer, holdTab, seenOrder } from '../src/ui/modal-focus';

type Item = { name: string; parent: string };
const item = (name: string, parent: string): Item => ({ name, parent });
const names = (items: Item[]) => items.map((i) => i.name);

it('turns round the buttons of a reversed footer, so Tab follows the stack a phone shows', () => {
  const items = [item('field', 'form'), item('other', 'form'), item('Cancel', 'footer'), item('Delete', 'footer')];
  const reversed = (parent: unknown) => parent === 'footer';
  expect(names(seenOrder(items, (i) => i.parent, reversed))).toEqual(['field', 'other', 'Delete', 'Cancel']);
});

it('keeps document order where nothing is reversed, and leaves a lone control alone', () => {
  const items = [item('a', 'x'), item('b', 'x'), item('c', 'y')];
  expect(names(seenOrder(items, (i) => i.parent, () => false))).toEqual(['a', 'b', 'c']);
  expect(names(seenOrder([item('only', 'footer')], (i) => i.parent, () => true))).toEqual(['only']);
});

it('turns round only neighbours with the same parent', () => {
  const items = [item('a', 'r'), item('b', 'r'), item('c', 'n'), item('d', 'r')];
  expect(names(seenOrder(items, (i) => i.parent, (p) => p === 'r'))).toEqual(['b', 'a', 'c', 'd']);
});

it('holds Tab with Option too, as Safari reaches buttons with it, and leaves it with ⌘ or Ctrl to the browser', () => {
  const focused: string[] = [];
  const control = (name: string) => ({ name, parentElement: null, getAttribute: () => null, matches: () => false, getClientRects: () => [{}], focus: () => { focused.push(name); } });
  const items = [control('first'), control('last')];
  vi.stubGlobal('document', { activeElement: items[1] });
  const press = (held: Partial<KeyboardEvent>) => holdTab({ querySelectorAll: () => items } as unknown as HTMLElement,
    { key: 'Tab', ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, preventDefault: () => {}, ...held } as KeyboardEvent);
  expect([press({}), press({ altKey: true }), press({ altKey: true, shiftKey: true }), press({ metaKey: true }), press({ ctrlKey: true })]).toEqual([true, true, true, false, false]);
  expect(focused).toEqual(['first', 'first', 'first']);
  vi.unstubAllGlobals();
});

it('makes the page under a layer usable once: a release after another layer has come leaves that one’s alone', () => {
  class Element {
    inert = false;
    parentElement: Element | null = null;
    children: Element[] = [];
    appendChild(child: Element) { child.parentElement = this; this.children.push(child); }
    remove() { this.parentElement!.children = this.parentElement!.children.filter((each) => each !== this); }
  }
  const body = new Element(), page = new Element(), node = new Element();
  vi.stubGlobal('HTMLElement', Element);
  vi.stubGlobal('document', { body });
  body.appendChild(page);
  const layer = bodyLayer();
  const detach = layer.attach(node as unknown as HTMLElement);
  expect([page.inert, node.inert, body.children]).toEqual([true, false, [page, node]]);
  layer.release();
  expect(page.inert).toBe(false);
  page.inert = true;
  detach();
  expect([page.inert, body.children]).toEqual([true, [page]]);
  vi.unstubAllGlobals();
});
