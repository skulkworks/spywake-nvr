/** The width a scrollbar takes in this browser: 0 where scrollbars overlay the page. */
export function scrollbarRoom(): number {
  if (typeof document === 'undefined') return 0;
  const probe = document.createElement('div');
  probe.style.cssText = 'position: fixed; left: -200px; top: 0; width: 100px; height: 100px; overflow: scroll';
  document.body.append(probe);
  const room = probe.offsetWidth - probe.clientWidth;
  probe.remove();
  return room;
}
